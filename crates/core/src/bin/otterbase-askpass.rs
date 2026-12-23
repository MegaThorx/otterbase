//! Asks for `ssh` in the tests of the core. The app does this itself.

fn main() {
    otterbase_core::transport::askpass::answer_if_asked();
    eprintln!("This only works when ssh starts it.");
    std::process::exit(1);
}
