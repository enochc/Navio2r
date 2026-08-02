use slint::{CloseRequestResponse, SharedString};

use hive::futures::StreamExt;
use hive::handler::Handler;
use hive::property::PropertyStream;
use log::debug;

pub struct MotorsWindow {}

slint::include_modules!();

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

impl MotorsWindow {
    pub fn launch(
        handler: Handler,
        initial: [f32; 4],
        streams: Vec<(&'static str, PropertyStream)>,
    ) {
        let window = MainWindow::new().unwrap();
        let window_weak = window.as_weak();

        window.set_motor1(initial[0]);
        window.set_motor2(initial[1]);
        window.set_motor3(initial[2]);
        window.set_motor4(initial[3]);

        // One task per motor property: push local or remote value changes
        // into the matching slider.
        for (name, mut stream) in streams {
            let window_weak = window_weak.clone();
            tokio::task::spawn(async move {
                while let Some(value) = stream.next().await {
                    let Ok(v) = value.to_string().parse::<f32>() else {
                        continue;
                    };
                    let window_weak = window_weak.clone();
                    let _ = window_weak.upgrade_in_event_loop(move |win| match name {
                        "m1" => win.set_motor1(v),
                        "m2" => win.set_motor2(v),
                        "m3" => win.set_motor3(v),
                        "m4" => win.set_motor4(v),
                        _ => {}
                    });
                }
            });
        }

        // Slider moves go out through a channel to a single task that owns
        // the Handler, so property sets happen one at a time and in order.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(String, f32)>();
        let mut handler_for_task = handler.clone();
        tokio::task::spawn(async move {
            while let Some((name, val)) = rx.recv().await {
                handler_for_task
                    .set_property_debounced(&name, val.into(), SEND_DEBOUNCE_MS)
                    .await;
            }
        });

        window.on_prop_changed(move |prop: SharedString, val: f32| {
            debug!("<<< prop changed: {:?}, {}", prop, val);
            let _ = tx.send((prop.to_string(), val));
        });

        window.window().on_close_requested(move || {
            println!("<< done");
            CloseRequestResponse::HideWindow
        });

        window.run().unwrap();
    }
}
