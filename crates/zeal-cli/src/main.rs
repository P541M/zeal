fn main() {
    println!(
        "zeal v{} (protocol v{})",
        env!("CARGO_PKG_VERSION"),
        zeal_protocol::PROTOCOL_VERSION
    );
}
