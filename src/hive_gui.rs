use std::time::{Duration, Instant};

use slint::{CloseRequestResponse, SharedString, Weak};

use hive::futures::StreamExt;
use hive::hive::Hive;
use hive::property::PropertyStream;
use hive::CancellationToken;
use log::{debug, info, warn};
use tokio::sync::mpsc::UnboundedReceiver;

pub struct MotorsWindow {}

slint::include_modules!();

const MOTORS: [&str; 4] = ["m1", "m2", "m3", "m4"];

// A slider drag can fire `changed` far more often than the network (or a
// human watching the result) needs, every pixel of mouse movement, easily
// 60+ times a second. Debouncing the outgoing set_property caps how often
// that actually hits the wire, first tick still sends immediately for
// responsiveness, everything else in a drag coalesces down to the value it
// settles on. See hive's Handler::set_property_debounced, this is the send
// side of the same leading+trailing pattern Property::backoff already does
// for local on_next callbacks (property.rs), which by itself doesn't touch
// outgoing traffic at all.
const SEND_DEBOUNCE_MS: u64 = 100;

// The flight computer holds the listening socket, so this side is the one
// that dials, and a failed connect just means the Pi isn't up yet. A flat
// retry interval is enough here: the Pi is the always-on end, so this runs
// for a few seconds at startup rather than for hours against a machine
// that's switched off.
const RECONNECT_INTERVAL: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const LINK_POLL: Duration = Duration::from_millis(100);

// Keep in step with KEEPALIVE in motor_server.rs, both ends were turned off
// together on 2026-08-11 to cut bench traffic. While it's off, a link that
// dies silently (wifi drop, Pi brownout) is not detected on either end, so
// the connection light can sit green on a connection that's already gone.
// Only a clean TCP close still registers.
const KEEPALIVE: bool = false;
const WAVE_TIMEOUT_MS: u64 = 800;

impl MotorsWindow {
    pub fn launch(flight_computer_addr: String) {
        let window = MainWindow::new().unwrap();
        let window_weak = window.as_weak();

        // Slider moves go out through a channel to the task that owns the
        // current session's Handler, so property sets happen one at a time
        // and in order, and so the sliders don't care whether a connection
        // exists at the moment they're dragged.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<(String, f32)>();

        window.on_prop_changed(move |prop: SharedString, val: f32| {
            debug!("<<< prop changed: {:?}, {}", prop, val);
            let _ = tx.send((prop.to_string(), val));
        });

        window.window().on_close_requested(move || {
            println!("<< done");
            CloseRequestResponse::HideWindow
        });

        tokio::task::spawn(connection_loop(flight_computer_addr, window_weak, rx));

        window.run().unwrap();
    }
}

fn set_light(window: &Weak<MainWindow>, connected: bool) {
    let _ = window
        .clone()
        .upgrade_in_event_loop(move |win| win.set_connected(connected));
}

// How many consecutive failed attempts between "still can't reach it"
// messages. At RECONNECT_INTERVAL that's roughly one line per 30s, enough
// to see it's still trying without burying everything else.
const FAILURE_LOG_EVERY: u32 = 15;

async fn connection_loop(
    addr: String,
    window: Weak<MainWindow>,
    mut rx: UnboundedReceiver<(String, f32)>,
) {
    info!("connecting to flight computer at {}", addr);
    let mut failures: u32 = 0;
    loop {
        if run_session(&addr, &window, &mut rx).await {
            failures = 0;
        } else {
            // Say something on the first failure and then occasionally.
            // Silence here is what made a stale address impossible to tell
            // apart from a broken build: the GUI just sat there with a red
            // light and no output at all.
            if failures % FAILURE_LOG_EVERY == 0 {
                warn!(
                    "cannot reach flight computer at {}, retrying every {}s. \
                     Check the address, that motor_server is running, and that \
                     both machines are on the same network.",
                    addr,
                    RECONNECT_INTERVAL.as_secs()
                );
            }
            failures = failures.saturating_add(1);
        }
        tokio::time::sleep(RECONNECT_INTERVAL).await;
    }
}

/// One connection to the flight computer, from dial to disconnect. Returns
/// true if a peer actually attached, false if the attempt never landed.
///
/// A Hive is single-use, `go` consumes it and it has no reconnect of its
/// own, so each attempt builds a fresh one and cancelling the token on the
/// way out is what stops the old one's tasks and closes its socket.
async fn run_session(
    addr: &str,
    window: &Weak<MainWindow>,
    rx: &mut UnboundedReceiver<(String, f32)>,
) -> bool {
    // Omitting wave_timeout_ms entirely is what disables the check, hive
    // keys off the presence of the key, not its value.
    let keepalive = if KEEPALIVE {
        format!("\nwave_timeout_ms = {}", WAVE_TIMEOUT_MS)
    } else {
        String::new()
    };
    let config = format!("connect = \"{}\"\nname = \"gui\"{}", addr, keepalive);
    let mut hive = Hive::new_from_str_unknown(&config);

    // Grab each motor property's change stream before go() consumes the
    // Hive. The clones keep working afterward since they're backed by the
    // property's own watch channel, not by the Hive struct itself.
    let mut streams: Vec<(&'static str, PropertyStream)> = Vec::new();
    for m in MOTORS {
        let prop = hive
            .get_mut_property_by_name(m)
            .unwrap_or_else(|| panic!("motor property {} missing", m));
        streams.push((m, prop.stream.clone()));
    }

    let token = CancellationToken::new();
    // `go(false, ..)` so a flight computer that isn't up yet doesn't park us
    // here, the wait below is ours to time out.
    let mut handler = hive.go(false, token.clone()).await;

    // Start feeding the sliders before waiting for the peer: the flight
    // computer sends its whole property set the moment we attach, and that
    // snapshot is what sets the sliders to the real resting throttle.
    for (name, mut stream) in streams {
        let window = window.clone();
        let token = token.clone();
        tokio::task::spawn(async move {
            loop {
                let value = tokio::select! {
                    _ = token.cancelled() => break,
                    v = stream.next() => match v {
                        Some(v) => v,
                        None => break,
                    },
                };
                let Ok(v) = value.to_string().parse::<f32>() else {
                    continue;
                };
                let _ = window.clone().upgrade_in_event_loop(move |win| match name {
                    "m1" => win.set_motor1(v),
                    "m2" => win.set_motor2(v),
                    "m3" => win.set_motor3(v),
                    "m4" => win.set_motor4(v),
                    _ => {}
                });
            }
        });
    }

    let deadline = Instant::now() + CONNECT_TIMEOUT;
    while handler.peer_count() == 0 {
        if Instant::now() >= deadline {
            token.cancel();
            return false;
        }
        tokio::time::sleep(LINK_POLL).await;
    }
    info!("connected to flight computer at {}", addr);
    set_light(window, true);

    // Anything dragged while disconnected is stale by definition, the
    // sliders have just been reset to the flight computer's actual state.
    // Drop it rather than flushing a burst of old throttle values at a
    // link that's one millisecond old.
    while rx.try_recv().is_ok() {}

    loop {
        tokio::select! {
            _ = tokio::time::sleep(LINK_POLL) => {
                // peer_count, not is_connected: is_connected goes true on
                // the TCP dial and would miss the peer going away.
                if handler.peer_count() == 0 {
                    break;
                }
            }
            Some((name, val)) = rx.recv() => {
                handler
                    .set_property_debounced(&name, val.into(), SEND_DEBOUNCE_MS)
                    .await;
            }
        }
    }

    warn!("lost connection to flight computer at {}", addr);
    set_light(window, false);
    token.cancel();
    true
}
