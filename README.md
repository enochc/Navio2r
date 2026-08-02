# Navio2r

Rust flight-computer code for a Navio2-based quadcopter, part of the
[HoverRug](../) project. This is the motor bring-up and bench-test stage:
a laptop-side GUI with sliders drives motor throttle over the network to a
binary running on the Pi, which turns that into real PWM output. It's a
test harness, not the final control path, RC receiver input is the
intended replacement once motor bring-up and arming are solid.

## Architecture

Two binaries share this crate:

- **`Navio2r`** (requires the `gui` feature): runs on a laptop or dev
  machine. A [Slint](https://slint.dev/) window with one slider per motor
  (`m1`-`m4`, 0-100%). Acts as a TCP server other clients connect to.
- **`motor_client`**: runs on the Pi. Connects out to the GUI, watches the
  `m1`-`m4` properties, and drives real PWM output on the Navio2's motor
  headers.

Both depend on [`hive`](https://github.com/enochc/hive), a reactive
property-sync library (checked out separately, see `Cargo.toml`'s path
dependency). Hive keeps the GUI's slider values and `motor_client`'s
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

- **Arming**: `motor_client` arms all 4 PWM channels to a constant idle
  pulse (~1000µs, the "0" end of the slider range) immediately on startup,
  before it even connects to the GUI. SimonK ESCs beep and refuse throttle
  until they see a valid low pulse, this is what arms them, not a bug. The
  resting state is always "armed, throttle at zero," never "unpowered" or
  "undefined."
- **Disconnect failsafe**: if the connection to the GUI drops, whether the
  GUI process exits cleanly or the link dies silently, `motor_client`
  forces every motor back to the idle pulse and holds it there until the
  connection is confirmed alive again. This is driven by `hive`'s own
  liveness check (`wave_timeout_ms`, see Configuration below), not
  something `motor_client` has to detect on its own.
- **Shutdown**: Ctrl-C on `motor_client` returns all motors to idle before
  the process exits.

## Building

```bash
# On the laptop/dev machine: GUI test client
cargo build --features gui --bin Navio2r

# On the Pi: actual motor output. Building without the gui feature keeps
# slint's native rendering backend out of this binary entirely.
cargo build --bin motor_client
```

## Running

Start the GUI first (it listens for connections), then point `motor_client`
at it from the Pi:

```bash
# laptop
./target/debug/Navio2r

# Pi
./target/debug/motor_client <gui-host>:<gui-port>
```

The GUI's listen address is currently set in `src/main.rs`'s inline TOML
config (`motors_toml`); update it to match your network before building.

## Configuration

`motor_client` sets two `hive` connection options in its config (see
`src/bin/motor_client.rs`):

- **`wave_timeout_ms`** (currently `800`): if `motor_client` hears nothing
  at all from the GUI for this long, it pings and waits the same interval
  again for a reply before declaring the link dead and forcing idle. Lower
  it for faster failsafe response on a reliable network, raise it if a
  flaky link causes false disconnects.
- **`max_message_size_bytes`**: left at `hive`'s 1 MiB default, far more
  than a throttle value needs. No reason to change this here.

PWM tuning constants (`PWM_FREQUENCY_HZ`, `MIN_PULSE_US`, `MAX_PULSE_US`,
`REFRESH_INTERVAL`) and the motor-to-PWM-channel mapping
(`MOTOR_CHANNELS`) live as named constants at the top of
`src/bin/motor_client.rs`.

The GUI sends slider changes with `Handler::set_property_debounced` (see
`src/hive_gui.rs`, `SEND_DEBOUNCE_MS`, currently 50ms) instead of a plain
`set_property`, so a drag coalesces down to one network send per 50ms
(plus one immediate send on the first tick) instead of one per pixel of
mouse movement.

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
