//! Run under guest supervision with a socket in a private runtime directory.
fn main() {
    if hack_vm_agent::run().is_err() {
        eprintln!("guest agent startup or listener failure");
        std::process::exit(1);
    }
}
