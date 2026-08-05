mod hive_gui;

use crate::hive_gui::MotorsWindow;
use hive::init_logging;
use log::LevelFilter;
use std::env;
slint::include_modules!();

// The flight computer holds the listening socket (see motor_server.rs), so
// this side dials it. An mDNS name rather than an IP because the Pi's DHCP
// address drifts and `.local` doesn't. Override with argv[1] if mDNS isn't
// working on your network.
const DEFAULT_FLIGHT_COMPUTER: &str = "aladdin.local:3000";

#[tokio::main]
async fn main() -> std::io::Result<()> {
    init_logging(Some(LevelFilter::Debug));

    let flight_computer = env::args()
        .nth(1)
        .unwrap_or_else(|| DEFAULT_FLIGHT_COMPUTER.to_string());

    // Nothing to set up before the window: the connection lives entirely in
    // the reconnect loop this starts, and the sliders take their values from
    // the flight computer's property snapshot once it attaches.
    MotorsWindow::launch(flight_computer);
    Ok(())
}
