mod hive_gui;

use hive::hive::Hive;
use hive::init_logging;
use hive::CancellationToken;
use log::LevelFilter;
use crate::hive_gui::MotorsWindow;
slint::include_modules!();

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let motors_toml = r#"
listen = "10.43.1.189:3000"
name = "Serv"
[Properties]
m1 = 50.43
m2 = 20
m3 = 0
m4 = 0
all = 0
    "#;

    init_logging(Some(LevelFilter::Debug));

    let mut hive_gui = Hive::new_from_str_unknown(motors_toml);

    // Grab each motor property's current value and a clone of its change
    // stream before go() consumes the Hive. The stream clones keep working
    // afterward since they're backed by the property's own watch channel,
    // not by the Hive struct itself.
    let motors = ["m1", "m2", "m3", "m4"];
    let mut initial = [0f32; 4];
    let mut streams = Vec::new();
    for (i, m) in motors.iter().enumerate() {
        let prop = hive_gui
            .get_mut_property_by_name(m)
            .unwrap_or_else(|| panic!("motor property {} missing from config", m));
        initial[i] = prop
            .get_value()
            .and_then(|v| v.to_string().parse::<f32>().ok())
            .unwrap_or(0.0);
        streams.push((*m, prop.stream.clone()));
    }

    // No liveness config needed on this side: motor_client is the one that
    // enables wave_timeout_ms and actively pings, this process answers any
    // PING it receives unconditionally (see hive's got_message). See
    // README.md "Configuration" for the full reasoning.
    let cancellation_token = CancellationToken::new();
    let handler = hive_gui.go(true, cancellation_token).await;

    MotorsWindow::launch(handler, initial, streams);
    Ok(())
}
