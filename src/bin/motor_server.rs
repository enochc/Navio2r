use hive::hive::Hive;
use hive::init_logging;
use hive::CancellationToken;
use log::{error, info, warn, LevelFilter};
use std::env;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PWM_CHIP_BASE: &str = "/sys/class/pwm/pwmchip0";

// Standard analog ESC signal: 50Hz frame rate, 1000-2000us pulse width.
// 1000us is also the idle/armed pulse, the "0" end of the 0-100 slider
// range, not "no signal". SimonK ESCs on this build beep and refuse
// throttle until they see a valid low pulse, so channels are armed into
// this idle pulse immediately at startup rather than left unpowered. See
// README.md "Safety" for why.
const PWM_FREQUENCY_HZ: u64 = 50;
const MIN_PULSE_US: u64 = 1000;
const MAX_PULSE_US: u64 = 2000;

// How often the idle/current pulse gets rewritten to sysfs. The Navio2 PWM
// driver cuts output if it isn't refreshed regularly, so this has to run
// continuously even when the commanded value hasn't changed (mirrors
// esc_thing.py's busy loop in the Python driver).
const REFRESH_INTERVAL: Duration = Duration::from_millis(20);

// Motors are wired to Navio2 header pins 1-4. Navio2's PWM channels are
// 0-indexed (channel N = header pin N+1, confirmed against Emlid's own
// docs: https://docs.emlid.com/navio2/dev/pwm-output/), so that's PWM
// channels 0-3, not 1-4. Corrected 2026-08-02 after channel 4 (= pin 5,
// not one of our motors) failed to export on real hardware and exposed
// the off-by-one; channels 1-3 had been silently "working" only because
// they're valid channels, just the wrong ones (pins 2-4's channels).
const MOTOR_CHANNELS: [(&str, u32); 4] = [("m1", 0), ("m2", 1), ("m3", 2), ("m4", 3)];

const WATCHDOG_TICK: Duration = Duration::from_millis(100);

// How long to wait for the listening socket to actually bind before giving
// up and exiting. Binding is local and immediate, this is slack, not a
// retry window.
const BIND_TIMEOUT: Duration = Duration::from_secs(2);

// DISABLED 2026-08-11 at the bench, both of these, deliberately.
//
// `KEEPALIVE` enables hive's liveness check (Peer::wave): each end pings the
// other whenever it's heard nothing for the timeout and drops the peer if
// the ping goes unanswered. It's the only thing that notices a link that
// dies silently rather than closing cleanly (wifi drop, Pi unplugged, a
// browning-out board). Off means a dead link looks connected until the OS
// notices, and the GUI's light stays green meanwhile.
//
// `FAILSAFE_ON_DISCONNECT` forces every motor back to the idle pulse when
// the last client goes away. **With it off, motors hold their last commanded
// throttle after the GUI disappears, and nothing on the Pi will stop them.**
// A crashed GUI, a closed laptop lid or a dropped wifi link leaves props
// spinning at whatever they were last told, indefinitely. The only ways to
// stop them are then physical: pull the battery, or SSH in and stop the
// service. Do not fly with this off, it's a bring-up convenience so a flaky
// link doesn't keep cutting throttle mid-test.
//
// Both are one-line reversions. Turn them back on together, the failsafe is
// much weaker without the keepalive since it can then only react to a clean
// TCP close.
const KEEPALIVE: bool = false;
const WAVE_TIMEOUT_MS: u64 = 800;
const FAILSAFE_ON_DISCONNECT: bool = false;

// The flight computer listens and the GUI dials it, not the other way
// round. The Pi is the always-on side, so having it hold a listening socket
// means there is nothing to reconnect: a GUI that starts, stops or restarts
// just connects when it's ready. 0.0.0.0 rather than a specific interface
// so this works over ethernet or wifi without knowing which one came up.
const DEFAULT_LISTEN_ADDR: &str = "0.0.0.0:3000";

struct PwmChannel {
    channel: u32,
}

impl PwmChannel {
    fn chan_dir(channel: u32) -> String {
        format!("{}/pwm{}", PWM_CHIP_BASE, channel)
    }

    /// Export the channel if needed, set its period, and arm it at idle.
    /// Mirrors Navio2/Python/navio/pwm.py's initialize/set_period/enable
    /// sequence.
    fn open(channel: u32) -> io::Result<Self> {
        let chan_dir = Self::chan_dir(channel);
        if !Path::new(&chan_dir).exists() {
            fs::write(format!("{}/export", PWM_CHIP_BASE), channel.to_string())?;
            // Sysfs populates the channel directory asynchronously after
            // export, give the kernel a moment before writing into it.
            for _ in 0..20 {
                if Path::new(&chan_dir).exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        let pwm = PwmChannel { channel };
        pwm.write_attr("period", 1_000_000_000 / PWM_FREQUENCY_HZ)?;
        pwm.write_attr("duty_cycle", MIN_PULSE_US * 1000)?;
        pwm.write_attr("enable", 1)?;
        Ok(pwm)
    }

    fn write_attr(&self, attr: &str, value: u64) -> io::Result<()> {
        fs::write(
            format!("{}/{}", Self::chan_dir(self.channel), attr),
            value.to_string(),
        )
    }

    fn set_pulse_us(&self, pulse_us: u64) -> io::Result<()> {
        let clamped = pulse_us.clamp(MIN_PULSE_US, MAX_PULSE_US);
        self.write_attr("duty_cycle", clamped * 1000)
    }
}

fn percent_to_pulse_us(percent: f32) -> u64 {
    let clamped = percent.clamp(0.0, 100.0) as f64 / 100.0;
    MIN_PULSE_US + ((MAX_PULSE_US - MIN_PULSE_US) as f64 * clamped).round() as u64
}

fn idle_all(targets: &[AtomicU64; 4]) {
    for target in targets.iter() {
        target.store(MIN_PULSE_US, Ordering::Relaxed);
    }
}

/// Build the listening Hive's config. The motor properties are declared
/// here rather than left to be auto-created, because this side is now the
/// server and a server sends its whole property set to each client as it
/// connects. Declaring them at 0 means a GUI that attaches sees the real
/// resting state, and sees it as a proper numeric value rather than an
/// empty property.
fn hive_config(listen_addr: &str) -> String {
    let properties: String = MOTOR_CHANNELS
        .iter()
        .map(|(name, _)| format!("{} = 0\n", name))
        .collect();
    // Omitting wave_timeout_ms entirely is what disables the check, hive
    // keys off the presence of the key, not its value.
    let keepalive = if KEEPALIVE {
        format!("wave_timeout_ms = {}\n", WAVE_TIMEOUT_MS)
    } else {
        String::new()
    };
    format!(
        "listen = \"{}\"\nname = \"flight_computer\"\n{}\n[Properties]\n{}",
        listen_addr, keepalive, properties
    )
}

#[tokio::main]
async fn main() {
    // Info, not Debug: this runs as a boot service and sits idle for long
    // stretches, so hive's per-message receive-path logging would fill the
    // journal on a bench Pi. Raise it to Debug by hand when chasing a
    // property-sync problem (that logging is what exposed the
    // cross-architecture hash mismatch).
    init_logging(Some(LevelFilter::Info));

    let listen_addr = env::args()
        .nth(1)
        .unwrap_or_else(|| DEFAULT_LISTEN_ADDR.to_string());

    // Arm every channel at idle before touching the network, so the ESCs
    // start beeping-then-armed rather than sitting unpowered until the
    // first slider move.
    let pwms: Vec<PwmChannel> = MOTOR_CHANNELS
        .iter()
        .map(|&(name, ch)| {
            PwmChannel::open(ch)
                .unwrap_or_else(|e| panic!("failed to arm pwm{} ({}): {}", ch, name, e))
        })
        .collect();
    info!(
        "armed {} channels at idle ({}us, {}Hz)",
        pwms.len(),
        MIN_PULSE_US,
        PWM_FREQUENCY_HZ
    );

    let targets: Arc<[AtomicU64; 4]> =
        Arc::new(std::array::from_fn(|_| AtomicU64::new(MIN_PULSE_US)));

    let refresh_targets = targets.clone();
    tokio::spawn(async move {
        loop {
            for (i, pwm) in pwms.iter().enumerate() {
                let pulse_us = refresh_targets[i].load(Ordering::Relaxed);
                if let Err(e) = pwm.set_pulse_us(pulse_us) {
                    warn!("failed to write pwm{}: {}", pwm.channel, e);
                }
            }
            tokio::time::sleep(REFRESH_INTERVAL).await;
        }
    });

    // The motors are already armed and idling at this point, so nothing
    // below is on the critical path for arming, it only ever adds throttle.
    // One Hive, built once and never rebuilt: it holds a listening socket,
    // so a GUI that starts, stops or restarts is just a peer arriving and
    // leaving. There is no connection for this side to lose and nothing to
    // retry.
    let mut hive = Hive::new_from_str_unknown(&hive_config(&listen_addr));

    for (i, (name, _channel)) in MOTOR_CHANNELS.iter().enumerate() {
        let targets = targets.clone();
        let prop = hive
            .get_mut_property_by_name(name)
            .unwrap_or_else(|| panic!("motor property {} missing", name));
        prop.on_next(move |value| {
            let numeric = value
                .val
                .as_float()
                .or_else(|| value.val.as_integer().map(|i| i as f64));
            match numeric {
                Some(v) => {
                    let pulse_us = percent_to_pulse_us(v as f32);
                    targets[i].store(pulse_us, Ordering::Relaxed);
                    info!("{} -> {:.1}% ({}us)", name, v, pulse_us);
                }
                None => warn!("{} received non-numeric value: {:?}", name, value),
            }
        });
    }

    let handler = hive.go(false, CancellationToken::new()).await;

    // Confirm the socket actually bound before claiming it did. `go` spawns
    // the Hive's run loop and returns immediately, and a bind failure only
    // surfaces as a panic inside that spawned task, which doesn't stop this
    // process. Without this check the line below printed "listening on
    // 0.0.0.0:3000" even when the port was already taken by another
    // instance, which is exactly the wrong thing to tell someone who is
    // trying to work out why their client can't connect. For a server,
    // is_connected flips true once the listener is bound and accepting.
    let deadline = Instant::now() + BIND_TIMEOUT;
    while !handler.is_connected() {
        if Instant::now() >= deadline {
            error!(
                "failed to bind {} after {:?}. Is another motor_server already \
                 running? Check `systemctl status motor_server` and `ss -tlnp | grep 3000`.",
                listen_addr, BIND_TIMEOUT
            );
            idle_all(&targets);
            tokio::time::sleep(REFRESH_INTERVAL * 3).await;
            std::process::exit(1);
        }
        tokio::time::sleep(WATCHDOG_TICK).await;
    }
    info!("listening on {}, watching m1-m4", listen_addr);

    if !FAILSAFE_ON_DISCONNECT {
        warn!("DISCONNECT FAILSAFE IS OFF: motors will hold their last commanded");
        warn!("throttle if the GUI goes away. Pull the battery or stop this");
        warn!("service to stop them. See FAILSAFE_ON_DISCONNECT in motor_server.rs.");
    }
    if !KEEPALIVE {
        warn!("KEEPALIVE IS OFF: a silently dead link (wifi drop, brownout) will");
        warn!("not be noticed, only a clean disconnect.");
    }

    // Connection watchdog. peer_count, not is_connected: a server sets
    // connected the moment it binds its listen port, so is_connected is true
    // here with no GUI in sight and would never report a disconnect.
    let watchdog_targets = targets.clone();
    let mut watchdog_handler = handler.clone();
    tokio::spawn(async move {
        let mut was_connected = false;
        loop {
            tokio::time::sleep(WATCHDOG_TICK).await;
            let connected = watchdog_handler.peer_count() > 0;
            if FAILSAFE_ON_DISCONNECT && !connected {
                idle_all(&watchdog_targets);
            }
            if connected != was_connected {
                if connected {
                    info!("GUI connected");
                } else if FAILSAFE_ON_DISCONNECT {
                    warn!("GUI disconnected, holding all motors at idle");
                    // Publish the idle state too, not just apply it. These
                    // values are what a reconnecting GUI is handed on
                    // connect, so leaving them at the last commanded
                    // throttle would show sliders up while the motors are
                    // actually held at idle.
                    for (name, _channel) in MOTOR_CHANNELS.iter() {
                        watchdog_handler
                            .set_property(name, Some(&0.0f32.into()))
                            .await;
                    }
                } else {
                    // Deliberate: failsafe disabled. The motors keep running
                    // at whatever they were last told. Say so loudly, this is
                    // the moment it matters.
                    warn!("GUI disconnected, FAILSAFE OFF, motors still running");
                }
                was_connected = connected;
            }
        }
    });

    tokio::signal::ctrl_c()
        .await
        .expect("failed to listen for ctrl-c");

    info!("Shutting down, returning all motors to idle.");
    idle_all(&targets);
    // Give the refresh task a couple of cycles to push the idle value
    // before the process exits and takes it with it.
    tokio::time::sleep(REFRESH_INTERVAL * 3).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The full slider-to-wire path, minus the sysfs write itself: what
    /// nanosecond duty cycle does a given slider percentage end up as.
    /// `set_pulse_us` clamps and multiplies by 1000, so this mirrors it.
    fn percent_to_duty_ns(percent: f32) -> u64 {
        percent_to_pulse_us(percent).clamp(MIN_PULSE_US, MAX_PULSE_US) * 1000
    }

    #[test]
    fn full_throttle_is_the_max_pulse() {
        // 100% has to reach 2000us, not 1999 or anything short of it, or the
        // top of the slider silently isn't full power.
        assert_eq!(percent_to_pulse_us(100.0), MAX_PULSE_US);
        assert_eq!(percent_to_pulse_us(100.0), 2000);
    }

    #[test]
    fn zero_throttle_is_the_idle_pulse() {
        assert_eq!(percent_to_pulse_us(0.0), MIN_PULSE_US);
        assert_eq!(percent_to_pulse_us(0.0), 1000);
    }

    #[test]
    fn throttle_maps_linearly_across_the_range() {
        assert_eq!(percent_to_pulse_us(25.0), 1250);
        assert_eq!(percent_to_pulse_us(50.0), 1500);
        assert_eq!(percent_to_pulse_us(75.0), 1750);
    }

    #[test]
    fn out_of_range_input_is_clamped_not_wrapped() {
        // A negative would underflow the u64 arithmetic if the clamp in
        // percent_to_pulse_us ever went missing, giving a garbage pulse
        // rather than idle.
        assert_eq!(percent_to_pulse_us(-10.0), MIN_PULSE_US);
        assert_eq!(percent_to_pulse_us(150.0), MAX_PULSE_US);
    }

    #[test]
    fn full_throttle_duty_cycle_fits_inside_the_pwm_period() {
        // The kernel rejects a duty cycle longer than the period, so full
        // throttle has to stay inside one 50Hz frame with room to spare.
        let period_ns = 1_000_000_000 / PWM_FREQUENCY_HZ;
        assert_eq!(period_ns, 20_000_000, "50Hz frame is 20ms");
        assert_eq!(percent_to_duty_ns(100.0), 2_000_000, "2ms pulse at 100%");
        assert!(percent_to_duty_ns(100.0) < period_ns);
    }

    #[test]
    fn every_motor_maps_to_a_distinct_channel() {
        // A duplicate here would mean two sliders driving one motor and
        // another motor never being written at all, which looked exactly
        // like a wiring fault the last time the mapping was wrong.
        let mut channels: Vec<u32> = MOTOR_CHANNELS.iter().map(|(_, ch)| *ch).collect();
        channels.sort();
        channels.dedup();
        assert_eq!(channels.len(), MOTOR_CHANNELS.len());
        assert_eq!(channels, vec![0, 1, 2, 3]);
    }

    #[test]
    fn keepalive_flag_controls_the_config_key() {
        // hive enables the liveness check on the presence of the key, so the
        // key has to be absent, not zero, when it's disabled.
        let config = hive_config("0.0.0.0:3000");
        assert_eq!(config.contains("wave_timeout_ms"), KEEPALIVE);
    }
}
