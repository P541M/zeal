//! Shared IPC wire protocol types and framing for Zeal.

/// Current Zeal daemon IPC protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_is_nonzero() {
        assert_eq!(PROTOCOL_VERSION, 1);
    }
}
