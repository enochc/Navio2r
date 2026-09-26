mod hive_gui;

use crate::hive_gui::MotorsWindow;
use hive::init_logging;
use log::LevelFilter;
use std::env;
slint::include_modules!();

// The flight computer holds the listening socket (see motor_server.rs), so
// this side dials it. An mDNS name rather than an IP because the Pi's DHCP
// address drifts and `.local` doesn't. Note the board's hostname is
// "alladin", two Ls, confirmed off its own shell prompt on 2026-08-11.
// Older notes spell it "aladdin", which does not resolve. Override with
// argv[1] if mDNS isn't working on your network.
const DEFAULT_FLIGHT_COMPUTER: &str = "10.43.1.22:3000";

#[tokio::main]
async fn main() -> std::io::Result<()> {
    // Info, not Debug. Debug turns on hive's per-message receive-path
    // logging, which is what you want when chasing a property-sync problem
    // (it's how the cross-architecture hash mismatch was found) and pure
    // noise the rest of the time.
    init_logging(Some(LevelFilter::Info));

    let flight_computer = env::args()
        .nth(1)
        .unwrap_or_else(|| DEFAULT_FLIGHT_COMPUTER.to_string());

    // Nothing to set up before the window: the connection lives entirely in
    // the reconnect loop this starts, and the sliders take their values from
    // the flight computer's property snapshot once it attaches.
    MotorsWindow::launch(flight_computer);
    Ok(())
}
