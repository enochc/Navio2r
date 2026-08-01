use hive::hive::Hive;
use hive::init_logging;
use hive::CancellationToken;
use log::{info, LevelFilter};

#[tokio::main]
async fn main() {
    init_logging(Some(LevelFilter::Debug));

    let mut client = Hive::new_from_str_unknown("connect = \"127.0.0.1:3000\"\nname=\"test_client\"");

    let motors = ["m1", "m2", "m3", "m4"];
    for m in motors {
        client
            .get_mut_property_by_name(m)
            .expect("motor property missing")
            .on_next(move |value| {
                info!(">>> {} changed to {:?}", m, value);
            });
    }

    let cancellation_token = CancellationToken::new();
    let mut handler = client.go(true, cancellation_token).await;

    info!("Connected. Watching m1-m4 for changes from the GUI.");
    info!("Setting m1 = 77 in 3 seconds to prove client -> server sync too.");
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    handler.set_property("m1", Some(&77.0f32.into())).await;

    // Stay connected so remote changes keep printing until you Ctrl+C.
    tokio::signal::ctrl_c().await.expect("failed to listen for ctrl-c");
    info!("Shutting down test client.");
}
