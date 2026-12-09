//! Run as guest PID 1 (`/init`) over `AF_VSOCK` or under supervision over a private Unix socket.
fn main() {
    if let Err(err) = hack_vm_agent::run() {
        eprintln!("hack-vm-agent startup or listener failure: {err}");
        std::process::exit(1);
    }
}
