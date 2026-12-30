use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

/// The domains of [`NetworkLevel::Strict`], with all below them: what the game and
/// the mod loaders themselves need. No site where anyone can receive data.
pub const STRICT_DOMAINS: [&str; 8] = [
    "minecraft.net",
    "minecraftservices.com",
    "mojang.com",
    "fabricmc.net",
    "minecraftforge.net",
    "neoforged.net",
    "quiltmc.org",
    "xboxlive.com",
];

/// Whether and how an instance's game is kept apart from the rest of the computer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SandboxSettings {
    /// Whether the user switched the sandbox on for the instance. `false` alone is no
    /// choice, as 2.0 also writes it for instances that were never switched. It is left
    /// out, as 2.1.0 takes it for one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub enabled: bool,
    /// Whether the user switched it off. Without either, the instance follows
    /// [`AppSettings::sandbox_all`]. 2.0 drops this, which leaves the instance to that.
    ///
    /// [`AppSettings::sandbox_all`]: super::AppSettings::sandbox_all
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub switched_off: bool,
    pub network: NetworkLevel,
    /// What [`NetworkLevel::Custom`] allows besides [`STRICT_DOMAINS`], as
    /// [`clean_domain`] returns it.
    pub domains: Vec<String>,
    /// Whether the game may read and change the clipboard. Left out while it may not,
    /// as the sync would take a new field for a change.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub clipboard: bool,
}

/// What a sandboxed game may connect to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NetworkLevel {
    /// The whole internet.
    #[default]
    Standard,
    /// Only [`STRICT_DOMAINS`].
    Strict,
    /// Also the user's own domains.
    Custom,
}

impl SandboxSettings {
    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the game is sandboxed. `sandbox_all` is the launcher's setting.
    pub fn is_enabled(&self, sandbox_all: bool) -> bool {
        self.enabled || (sandbox_all && !self.switched_off)
    }

    /// Whether the user switched the sandbox on or off for the instance itself.
    pub fn is_chosen(&self) -> bool {
        self.enabled || self.switched_off
    }

    /// The domains and addresses the game may connect to, or `None` for any.
    pub fn allowed_domains(&self) -> Option<Vec<String>> {
        let own: &[String] = match self.network {
            NetworkLevel::Standard => return None,
            NetworkLevel::Strict => &[],
            NetworkLevel::Custom => &self.domains,
        };
        Some(STRICT_DOMAINS.iter().map(|domain| domain.to_string()).chain(own.iter().cloned()).collect())
    }
}

/// The domain or address that the user means by `text`, which can also be a web
/// address, with its port if it has one. `None` if it is neither.
pub fn clean_domain(text: &str) -> Option<String> {
    let text = text.trim();
    let text = text.split_once("://").map_or(text, |(_, rest)| rest);
    let text = text.split(['/', '?', '#']).next()?;
    let text = text.strip_prefix("*.").unwrap_or(text).trim_end_matches('.');
    if let Ok(address) = text.trim_matches(['[', ']']).parse::<IpAddr>() {
        return Some(address.to_string());
    }
    if let Ok(address) = text.parse::<SocketAddr>() {
        return (address.port() != 0).then(|| address.to_string());
    }
    let (host, port) = match text.split_once(':') {
        Some((host, port)) => (host, Some(port.parse::<u16>().ok().filter(|port| *port != 0)?)),
        None => (text, None),
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    // A single name would allow a whole top-level domain, such as `com`.
    let is_domain = host.contains('.') && host.len() <= 253 && host.split('.').all(|part| {
        !part.is_empty() && part.len() <= 63 && part.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    });
    is_domain.then(|| port.map_or(host.clone(), |port| format!("{host}:{port}")))
}

/// The domain or address in what [`clean_domain`] returned, and its port.
pub fn split_port(domain: &str) -> (String, Option<u16>) {
    if domain.parse::<IpAddr>().is_ok() {
        return (domain.to_string(), None);
    }
    if let Ok(address) = domain.parse::<SocketAddr>() {
        return (address.ip().to_string(), Some(address.port()));
    }
    let (host, port) = domain.split_once(':').unwrap_or((domain, ""));
    (host.to_string(), port.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_domain_is_read_from_what_users_paste() {
        for (text, domain) in [
            ("Play.Example.org", Some("play.example.org")),
            (" https://example.org/a?b#c ", Some("example.org")),
            ("*.example.org.", Some("example.org")),
            ("example.org:25565", Some("example.org:25565")),
            ("https://Example.org.:8443/a", Some("example.org:8443")),
            ("192.168.1.5:25570", Some("192.168.1.5:25570")),
            ("[2001:db8::1]:25570", Some("[2001:db8::1]:25570")),
            ("example.org:", None),
            ("example.org:0", None),
            ("example.org:70000", None),
            ("192.168.1.5", Some("192.168.1.5")),
            ("[2001:db8::1]", Some("2001:db8::1")),
            ("com", None),
            ("", None),
            ("exa mple.org", None),
            ("example..org", None),
        ] {
            assert_eq!(clean_domain(text).as_deref(), domain, "{text}");
            // What was saved is checked and split again.
            assert_eq!(domain.and_then(clean_domain).as_deref(), domain, "{text}");
        }
        for (domain, host, port) in [
            ("example.org", "example.org", None), ("example.org:1", "example.org", Some(1)), ("10.0.0.1:1", "10.0.0.1", Some(1)),
            ("10.0.0.1", "10.0.0.1", None), ("2001:db8::1", "2001:db8::1", None), ("[2001:db8::1]:1", "2001:db8::1", Some(1)),
        ] {
            assert_eq!(split_port(domain), (host.to_string(), port), "{domain}");
        }
    }

    #[test]
    fn an_instances_own_choice_wins_over_the_launchers() {
        for (json, with_all, without) in [
            ("{}", true, false),
            (r#"{"network":"strict"}"#, true, false),
            (r#"{"enabled":true}"#, true, true),
            (r#"{"switchedOff":true}"#, false, false),
            // From 2.0, which had no way to tell a choice.
            (r#"{"enabled":false,"network":"standard","domains":[]}"#, true, false),
            (r#"{"enabled":false,"network":"strict","domains":[]}"#, true, false),
        ] {
            let read: SandboxSettings = serde_json::from_str(json).unwrap();
            // Saved and read again, "off" must not turn into "no choice".
            let saved = serde_json::to_string(&read).unwrap();
            assert!(!saved.contains(r#""enabled":false"#), "2.1.0 would never sandbox it: {saved}");
            let read: SandboxSettings = serde_json::from_str(&saved).unwrap();
            assert_eq!((read.is_enabled(true), read.is_enabled(false)), (with_all, without), "{json}");
        }
    }

    #[test]
    fn only_the_custom_level_uses_the_users_domains() {
        let mut settings = SandboxSettings { enabled: true, domains: vec!["example.org".into()], ..Default::default() };
        assert_eq!(settings.allowed_domains(), None);
        settings.network = NetworkLevel::Strict;
        assert!(!settings.allowed_domains().unwrap().contains(&"example.org".to_string()));
        settings.network = NetworkLevel::Custom;
        let allowed = settings.allowed_domains().unwrap();
        assert!(allowed.contains(&"example.org".to_string()) && allowed.contains(&"mojang.com".to_string()));
    }
}
