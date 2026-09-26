# Navio2r

Rust flight-computer code for a Navio2-based quadcopter, part of the
[HoverRug](../) project. This is the motor bring-up and bench-test stage:
a laptop-side GUI with sliders drives motor throttle over the network to a
binary running on the Pi, which turns that into real PWM output. It's a
test harness, not the final control path, RC receiver input is the
intended replacement once motor bring-up and arming are solid.

## Architecture

Two binaries share this crate:

- **`motor_server`**: runs on the Pi, started at boot by systemd. Holds a
  listening socket, watches the `m1`-`m4` properties, and drives real PWM
  output on the Navio2's motor headers.
- **`Navio2r`** (requires the `gui` feature): runs on a laptop or dev
  machine. A [Slint](https://slint.dev/) window with one slider per motor
  (`m1`-`m4`, 0-100%). Dials the Pi and retries until it answers.

**The Pi listens and the laptop dials, not the other way round.** The Pi is
the always-on side, so giving it the listening socket means it has no
connection to lose and nothing to reconnect: a GUI that starts, stops or
restarts is just a peer arriving and leaving. Only the intermittent side
needs retry logic, and it only ever needs it for the few seconds the Pi
takes to boot. This also puts the property snapshot the right way round,
see "No throttle on connect" under Safety.

The GUI shows a connection light: red with no flight computer attached,
green while it's connected to `motor_server`.

Both depend on [`hive`](https://github.com/enochc/hive), a reactive
property-sync library (checked out separately, see `Cargo.toml`'s path
dependency). Hive keeps the GUI's slider values and `motor_server`'s
internal state in sync over a plain TCP connection: move a slider, the
change propagates automatically, no manual polling.

## Hardware

- Raspberry Pi with a [Navio2](https://navio2.hipi.io/) autopilot HAT
- 4 motors on 30A SimonK ESCs, wired to Navio2 header pins 1-4. Navio2's PWM
  *channels* are 0-indexed while the header pin labels are 1-indexed
  (channel N = pin N+1, see [Emlid's PWM docs](https://docs.emlid.com/navio2/dev/pwm-output/)),
  so that's PWM channels 0-3: `m1`→pwm0, `m2`→pwm1, `m3`→pwm2, `m4`→pwm3.

## Safety

**Test with propellers off until you've verified the failsafe behavior
described below on your own hardware.**

> **The disconnect failsafe and the link keepalive are both switched off
> right now** (`FAILSAFE_ON_DISCONNECT` and `KEEPALIVE` in
> `src/bin/motor_server.rs`, disabled 2026-08-11 for bench work). While they
> are off, motors hold their last commanded throttle if the GUI goes away,
> and a link that dies silently isn't noticed at all. Stopping the motors in
> that state means pulling the battery or stopping the service. Turn both
> back on before flying. `motor_server` logs a warning at startup and again
> on every disconnect while they're off.

- **Arming**: `motor_server` arms all 4 PWM channels to a constant idle
  pulse (~1000µs, the "0" end of the slider range) immediately on startup,
  before it binds anything. SimonK ESCs beep and refuse throttle until they
  see a valid low pulse, this is what arms them, not a bug. The resting
  state is always "armed, throttle at zero," never "unpowered" or
  "undefined." Since the service starts at boot, the ESCs are armed and
  idling from power-on whether or not a GUI ever appears.
- **No throttle on connect**: a hive server sends its entire property set to
  each client as it connects. Because the Pi is the server, that snapshot
  flows Pi to GUI: the sliders adopt the flight computer's actual state on
  connect. Nothing flows the other way until someone moves a slider, so a Pi
  reboot or a recovered link can't spin motors up on its own. This is the
  main reason the connection points this way. With the roles reversed the
  GUI would push its parked slider positions at a freshly booted Pi, and a
  GUI left at 40% would mean motors at 40% with no human input anywhere.
- **Disconnect failsafe** (currently disabled, see above): when
  `FAILSAFE_ON_DISCONNECT` is on and the GUI goes away, `motor_server`
  forces every motor back to the idle pulse and holds it there. It also
  republishes `m1`-`m4` as 0, so the values a reconnecting GUI is handed
  match the motors' real state rather than the last commanded throttle.
  Detecting a link that dies *silently* rather than closing cleanly needs
  `KEEPALIVE` on as well, which is why the two belong together: on its own
  the failsafe only reacts to a clean TCP close.
- **Shutdown**: Ctrl-C on `motor_server` returns all motors to idle before
  the process exits. This is independent of the failsafe flag, and stopping
  the systemd service does the same thing.
- **Not a flight controller**: there is no attitude estimation, no mixing
  and no stabilization here, four sliders drive four motors open-loop. Even
  with correct props and thrust, a frame running all four at one throttle
  will tip rather than hover. This is throttle bring-up only.

## Building

```bash
# On the laptop/dev machine: GUI test client
cargo build --features gui --bin Navio2r

# On the Pi: actual motor output. Building without the gui feature keeps
# slint's native rendering backend out of this binary entirely.
cargo build --bin motor_server
```

## Running

`motor_server` runs on the Pi at boot (see below). On the laptop, the GUI
takes the flight computer's address as its only argument, defaulting to
`alladin.local:3000`:

```bash
./target/debug/Navio2r
```

```bash
./target/debug/Navio2r 192.168.1.42:3000
```

Order doesn't matter. Start the GUI before the Pi is up and it retries
every 2s until the Pi answers, then the light goes green. `.local` is used
rather than an IP because the Pi's DHCP address drifts and its mDNS name
doesn't; pass an explicit address if mDNS isn't working on your network.

To run `motor_server` by hand instead of via systemd (it defaults to
`0.0.0.0:3000`):

```bash
sudo ./target/debug/motor_server
```

### Autostart on the Pi

`motor_server.service` runs it at boot so the ESCs are armed and idling
from power-on. Build a release binary on the Pi first:

```bash
cargo build --release --bin motor_server
```

Copy the unit in, then edit its `ExecStart` to the absolute path of the
binary on that machine. That's the only line that depends on your layout,
the unit deliberately sets no `WorkingDirectory` (motor_server only touches
absolute paths, and a stale one fails the unit with `status=200/CHDIR`
before `ExecStart` even runs):

```bash
sudo cp ~/hoverrug/Navio2r/motor_server.service /etc/systemd/system/
```

```bash
sudo systemctl daemon-reload && sudo systemctl enable --now motor_server
```

```bash
systemctl status motor_server && journalctl -u motor_server -f
```

You want `active (running)` and `enabled`. Note that `daemon-reload` is
required after *editing* a unit that's already installed, not just after
copying a new one.

The unit runs as root because `/sys/class/pwm` is root-owned on the Emlid
image. `Restart=always` is only a backstop for the process actually dying,
a GUI that's down is just a peer that isn't attached and is not a service
failure. A wrong `ExecStart` path also counts as dying, so a bad path shows
up as the unit failing and retrying every 5s rather than as a single error.

Before enabling this, check that `arducopter` isn't also set to start on
boot (`sudo systemctl status arducopter`), it grabs the sensors over SPI
and the two can't share the bus.

## Configuration

**`wave_timeout_ms`** (`800` when enabled, currently omitted): if either end
hears nothing at all from the other for this long, it pings and waits the
same interval again for a reply before declaring the link dead. hive enables
the check on the *presence* of the key, so disabling it means leaving the
key out entirely rather than setting it to 0. Both ends gate it behind a
`KEEPALIVE` constant and both are off right now; flip them together, a
mismatch just means one end pings and the other never does. Lower the
timeout for faster failsafe response on a reliable network, raise it if a
flaky link causes false disconnects. **`max_message_size_bytes`** is left at
`hive`'s 1 MiB default, far more than a throttle value needs.

PWM tuning constants (`PWM_FREQUENCY_HZ`, `MIN_PULSE_US`, `MAX_PULSE_US`,
`REFRESH_INTERVAL`), the motor-to-PWM-channel mapping (`MOTOR_CHANNELS`),
and `DEFAULT_LISTEN_ADDR` live as named constants at the top of
`src/bin/motor_server.rs`.

The GUI's side is in `src/hive_gui.rs`:

- **`RECONNECT_INTERVAL`** (2s): how often to redial when the flight
  computer isn't answering. Flat rather than backed off, since this only
  runs while the Pi is booting.
- **`CONNECT_TIMEOUT`** (3s): how long one attempt gets before it's
  cancelled and rebuilt. hive's own connect loop retries internally on a
  10s timer, slower than we want, so each attempt is capped here rather
  than left to hive's pacing.
- **`SEND_DEBOUNCE_MS`** (100ms): slider changes go out with
  `Handler::set_property_debounced` instead of a plain `set_property`, so a
  drag coalesces down to one network send per window (plus one immediate
  send on the first tick) instead of one per pixel of mouse movement.

The GUI also drops anything dragged while disconnected rather than flushing
it at a fresh link, since the sliders are reset to the flight computer's
real state the moment one is established.

## Status / known gaps

- No arming/throttle ramp-up sequencing beyond the idle-pulse-at-startup
  behavior described above.
- The GUI is a bench-test tool, not the intended flight control input.
  Real RC receiver input (Navio2 RCInput, PPM/SBUS) is the planned
  replacement once motor bring-up is solid, the GUI stays around
  afterward as a test tool either way.
- Rust talks to the Navio2 hardware directly (sysfs for PWM), it doesn't
  shell out to the project's Python driver code. That Python code (see the
  repository root) remains a reference for sensor-reading algorithms that
  still need a Rust port, it isn't part of this binary's flight loop.

## License

No license file yet, treat as unpublished/private.
