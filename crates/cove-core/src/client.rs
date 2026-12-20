//! The client address of the request being served, for the audit log (E20.2).
//!
//! The HTTP layer (`ferabido-cove`) resolves the client address (behind a trusted proxy from the forwarding
//! headers) and runs the rest of the request inside [`with_client_address`]. Services that write audit
//! entries read it with [`client_address`]; they never take it as a parameter, so no caller can forget
//! it. The value lives in a task-local: work that is moved to another task (a spawned task) does not see
//! it, and then the entry has no address.

use std::future::Future;
use std::net::IpAddr;

tokio::task_local! {
    static CLIENT: Option<IpAddr>;
}

/// Runs `future` with `address` as the client address of the current request.
pub async fn with_client_address<F: Future>(address: Option<IpAddr>, future: F) -> F::Output {
    CLIENT.scope(address, future).await
}

/// The client address of the request being served, if the HTTP layer set one.
pub fn client_address() -> Option<IpAddr> {
    CLIENT.try_with(|address| *address).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_address_is_visible_inside_the_scope_only() {
        assert_eq!(client_address(), None);
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let seen = with_client_address(Some(ip), async { client_address() }).await;
        assert_eq!(seen, Some(ip));
        assert_eq!(client_address(), None);
    }
}
