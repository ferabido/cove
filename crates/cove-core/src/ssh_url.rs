//! The SSH clone URL of a repository (E06.10).
//!
//! The wiring tells the context where SSH is reachable ([`SshAdvertisement`]: a host, by default the host of
//! the instance URL, and the port clients should use, by default the one the server listens on); it tells
//! nothing when SSH is switched off, and then the URL is empty. The form follows the port: on port 22 the
//! short scp-like `git@host:owner/repo.git`, otherwise `ssh://git@host:port/owner/repo.git`. An IPv6 host
//! always gets the `ssh://` form with brackets, since the scp-like form cannot hold one.

use crate::ctx::Ctx;

/// Where SSH is reachable from outside: what `ssh.advertised_host` and `ssh.advertised_port` say.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SshAdvertisement {
    /// The host name to show; `None` takes the host of the instance's base URL.
    pub host: Option<String>,
    /// The port to show.
    pub port: u16,
}

impl SshAdvertisement {
    /// An advertisement of `port` on the host of the instance URL.
    pub fn new(host: Option<String>, port: u16) -> Self {
        Self { host, port }
    }
}

/// The host part of an instance URL (`https://git.example.org:8443/x` is `git.example.org`; an IPv6 host
/// keeps its brackets). `None` when there is none.
pub fn host_of_url(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = if authority.starts_with('[') {
        let end = authority.find(']')?;
        &authority[..=end]
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_owned())
}

/// The clone URL for `host`, `port` and the repository `owner/name`.
pub fn clone_url(host: &str, port: u16, owner: &str, name: &str) -> String {
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    if port == 22 && !host.starts_with('[') {
        format!("git@{host}:{owner}/{name}.git")
    } else {
        format!("ssh://git@{host}:{port}/{owner}/{name}.git")
    }
}

impl Ctx {
    /// The SSH clone URL of `owner/name`, or an empty string when SSH is switched off.
    pub fn ssh_clone_url(&self, owner: &str, name: &str) -> String {
        let Some(ad) = self.ssh_advertisement() else {
            return String::new();
        };
        let host = ad
            .host
            .filter(|host| !host.is_empty())
            .or_else(|| host_of_url(&self.base_url()))
            .unwrap_or_else(|| "localhost".to_owned());
        clone_url(&host, ad.port, owner, name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_follows_the_port() {
        assert_eq!(
            clone_url("git.example.org", 22, "alice", "demo"),
            "git@git.example.org:alice/demo.git"
        );
        assert_eq!(
            clone_url("git.example.org", 2222, "alice", "demo"),
            "ssh://git@git.example.org:2222/alice/demo.git"
        );
        assert_eq!(
            clone_url("::1", 22, "alice", "demo"),
            "ssh://git@[::1]:22/alice/demo.git"
        );
        assert_eq!(
            clone_url("[::1]", 2222, "alice", "demo"),
            "ssh://git@[::1]:2222/alice/demo.git"
        );
    }

    #[test]
    fn the_host_comes_from_the_instance_url() {
        assert_eq!(
            host_of_url("https://git.example.org").as_deref(),
            Some("git.example.org")
        );
        assert_eq!(
            host_of_url("http://git.example.org:3000/x/y").as_deref(),
            Some("git.example.org")
        );
        assert_eq!(host_of_url("http://127.0.0.1:3000").as_deref(), Some("127.0.0.1"));
        assert_eq!(host_of_url("http://[::1]:3000").as_deref(), Some("[::1]"));
        assert_eq!(host_of_url("http://u:p@host:1/").as_deref(), Some("host"));
        assert_eq!(host_of_url("http://"), None);
    }
}
