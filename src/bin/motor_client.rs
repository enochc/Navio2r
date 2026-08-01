use hive::hive::Hive;
use hive::init_logging;
use hive::CancellationToken;
use log::{info, warn, LevelFilter};
use std::env;

// Placeholder for real PWM output (Navio2 PWM sysfs, mirroring navio.pwm in
// the Python driver). Left as a stub deliberately, wiring this to actual
// hardware means spinning real motors and needs its own arming/safety pass.
fn apply_motor_output(name: &str, value: f32) {
    info!("(stub) would set {} PWM output to {:.2}", name, value);
}

#[tokio::main]
async fn main() {
    init_logging(Some(LevelFilter::Info));

    let server_addr = env::args().nth(1).unwrap_or_else(|| {
        eprintln!("usage: motor_client <gui-host:port>  (e.g. motor_client 192.168.100.106:3000)");
        std::process::exit(1);
    });

    let config = format!("connect = \"{}\"\nname = \"flight_computer\"", server_addr);
    let mut client = Hive::new_from_str_unknown(&config);

    let motors = ["m1", "m2", "m3", "m4"];
    for m in motors {
        client
            .get_mut_property_by_name(m)
            .unwrap_or_else(|| panic!("motor property {} missing", m))
            .on_next(move |value| {
                let numeric = value
                    .val
                    .as_float()
                    .or_else(|| value.val.as_integer().map(|i| i as f64));
                match numeric {
                    Some(v) => apply_motor_output(m, v as f32),
                    None => warn!("{} received non-numeric value: {:?}", m, value),
                }
            });
    }

    let cancellation_token = CancellationToken::new();
    let _handler = client.go(true, cancellation_token).await;

    info!("Connected to {}. Watching m1-m4.", server_addr);
    tokio::signal::ctrl_c().await.expect("failed to listen for ctrl-c");
    info!("Shutting down motor client.");
}
