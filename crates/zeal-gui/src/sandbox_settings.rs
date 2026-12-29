//! The network and container settings of the Permissions section. The daemon decides what is
//! valid and what is enforced; this only helps the user to get there.

use crate::settings_model::SettingsViewState;
use zeal_core::SandboxSettings;
use zeal_protocol::{ClientCommand, SandboxMode, SandboxSupport};

/// A quick look at a host entry before it is sent. The daemon has the full rules.
///
/// # Errors
///
/// Why the entry cannot be a host.
pub fn check_host_entry(entry: &str) -> Result<(), &'static str> {
    if entry.is_empty() {
        Err("Type a host name first.")
    } else if entry == "*" {
        Err("\"*\" alone is not allowed. Name the hosts.")
    } else if !entry.is_ascii() {
        Err("Write non-ASCII names in punycode.")
    } else if entry.contains(|c: char| c.is_whitespace() || c.is_control()) {
        Err("A host cannot contain spaces.")
    } else if entry.contains("://") || entry.contains(['/', '\\', '?', '#', '@']) {
        Err("Enter only a host, such as example.com or *.example.com, without scheme or path.")
    } else {
        Ok(())
    }
}

/// What the sandbox and network settings really do on the daemon's system.
#[must_use]
pub fn network_note(support: &SandboxSupport, settings: &SandboxSettings) -> &'static str {
    if settings.mode == SandboxMode::Off {
        "The sandbox is off, so nothing limits filesystem writes or the network."
    } else if settings.app_container && !support.app_container {
        "AppContainer (experimental) is not available on this system, so sandboxed processes are \
         refused."
    } else if settings.app_container {
        "AppContainer (experimental; external agents unverified): sandboxed processes reach the \
         network only through Zeal's proxy. Without a host list it allows every public host and \
         no private address. The terminal and read only mode are refused."
    } else if support.network_allowlist && support.syscall_filter {
        "Enforced by a network namespace: with a host list, the only way out is Zeal's proxy. \
         Filesystem write isolation and a system call filter apply too."
    } else if support.network_allowlist {
        "Enforced by the system sandbox: with a host list, only Zeal's ports on localhost can \
         be reached. Filesystem write isolation applies too."
    } else if support.network_block {
        "This system can block the network but not limit it to hosts: with a host list, \
         sandboxed processes are refused."
    } else if !support.fs_write_isolation {
        if support.resource_quotas {
            "Default mode enforces process-tree kill and resource quotas, not OS filesystem write \
             isolation or network limits. With a host list, read_only, or network access off, \
             sandboxed processes are refused."
        } else {
            "Default mode enforces process-tree kill, not OS filesystem write isolation or \
             network limits. With a host list, read_only, or network access off, sandboxed \
             processes are refused."
        }
    } else {
        "This system cannot limit the network. With a host list, or with network access off, \
         sandboxed processes are refused."
    }
}

impl SettingsViewState {
    /// Saves the typed host as a new entry of the allowlist. The field keeps the text until
    /// the file holds it.
    pub fn build_add_host_command(&mut self) -> Option<ClientCommand> {
        let host = self.host_input.trim().to_string();
        if let Err(reason) = check_host_entry(&host) {
            self.show_error(reason);
            return None;
        }
        let mut hosts = self.parsed_config.sandbox.network_allowlist.clone();
        if hosts.contains(&host) {
            self.show_error("That host is already listed.");
            return None;
        }
        hosts.push(host.clone());
        let command = self.build_allowlist_command(hosts)?;
        self.host_sent = Some(host);
        Some(command)
    }

    pub fn build_remove_host_command(&mut self, host: &str) -> Option<ClientCommand> {
        let mut hosts = self.parsed_config.sandbox.network_allowlist.clone();
        hosts.retain(|entry| entry != host);
        self.build_allowlist_command(hosts)
    }

    fn build_allowlist_command(&mut self, hosts: Vec<String>) -> Option<ClientCommand> {
        let literal =
            toml::Value::Array(hosts.into_iter().map(toml::Value::String).collect()).to_string();
        self.build_set_config_value_command("sandbox", "network_allowlist", &literal)
    }

    /// Empties the field once the entry that was sent is in the file.
    pub(crate) fn host_saved(&mut self, listed: &[String]) {
        if self
            .host_sent
            .as_ref()
            .is_some_and(|sent| listed.contains(sent))
        {
            let sent = self.host_sent.take().unwrap_or_default();
            if self.host_input.trim() == sent {
                self.host_input.clear();
            }
        }
    }
}
