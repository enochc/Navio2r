fn main() {
    // Skip compiling the slint UI entirely for non-gui builds (motor_server),
    // so building that binary doesn't require slint's native backend.
    if std::env::var("CARGO_FEATURE_GUI").is_ok() {
        slint_build::compile("ui/thing.slint").unwrap();
    }
}