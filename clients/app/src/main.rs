#[cfg(target_os = "linux")]
fn main() {
    freefall_app::linux::app::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("DriVon runs on Linux.");
}
