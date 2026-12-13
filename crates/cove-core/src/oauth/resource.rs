//! Resource indicators (RFC 8707): which resources of an instance a token can be issued for.
//!
//! The instance itself (its base URL: the REST API, git over HTTP) and its MCP endpoint (`/mcp`) are
//! resources. An authorization request or token request names one with `resource`; the access token is
//! then bound to it (its audience) and every interface refuses a token bound to another resource
//! ([`crate::tokens::authenticate_token_for`]).

/// The path of the MCP endpoint below the base URL.
const MCP_SUFFIX: &str = "/mcp";

/// The canonical identifier of the MCP endpoint of an instance with this base URL, the resource MCP
/// clients name and the audience of their tokens.
pub fn mcp_resource(base_url: &str) -> String {
    format!("{}{MCP_SUFFIX}", super::issuer(base_url))
}

/// The canonical form of a `resource` parameter, or `None` when it names no resource of this instance.
/// Only the instance's base URL and its MCP endpoint qualify; a trailing `/` does not matter.
pub fn canonical_resource(base_url: &str, resource: &str) -> Option<String> {
    let base = super::issuer(base_url);
    let resource = resource.trim_end_matches('/');
    (resource == base || resource == mcp_resource(&base)).then(|| resource.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_instance_and_its_mcp_endpoint_are_resources() {
        let base = "https://git.example.org/";
        assert_eq!(mcp_resource(base), "https://git.example.org/mcp");
        for (resource, canonical) in [
            ("https://git.example.org", Some("https://git.example.org")),
            ("https://git.example.org/", Some("https://git.example.org")),
            ("https://git.example.org/mcp", Some("https://git.example.org/mcp")),
            (
                "https://git.example.org/mcp/",
                Some("https://git.example.org/mcp"),
            ),
            ("https://git.example.org/api", None),
            ("https://git.example.org/mcp/x", None),
            ("https://other.example.org/mcp", None),
            ("http://git.example.org/mcp", None),
            ("", None),
        ] {
            assert_eq!(
                canonical_resource(base, resource).as_deref(),
                canonical,
                "{resource}"
            );
        }
    }
}
