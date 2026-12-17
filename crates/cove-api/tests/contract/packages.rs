//! Packages (E23.4): lists, versions, files, link, unlink and delete, checked against Gitea's schemas.

use cove_core::Actor;
use cove_core::packages::generic::{self, GenericFile};

use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let ctx = w.server.services().clone();
    // Published through the registry's own interface; here through the service.
    for (version, content) in [("1.0", "one"), ("1.1", "second")] {
        generic::upload_bytes(
            &ctx,
            &Actor::System,
            GenericFile::new("alice", "tool", version, "tool.bin"),
            None,
            content.as_bytes(),
        )
        .await
        .unwrap();
    }
    let pkg = [("owner", "alice"), ("type", "generic"), ("name", "tool")];
    let ver = |v: &'static str| {
        [
            ("owner", "alice"),
            ("type", "generic"),
            ("name", "tool"),
            ("version", v),
        ]
    };

    let r = w
        .expect(
            200,
            "GET",
            "/packages/{owner}",
            &[("owner", "alice")],
            "",
            None,
            b,
        )
        .await;
    assert_eq!(r.header("x-total-count"), Some("2"));
    let listed = body(&r);
    assert_eq!(listed[0]["type"], "generic");
    assert_eq!(listed[0]["owner"]["login"], "alice");
    let r = w
        .expect(
            200,
            "GET",
            "/packages/{owner}",
            &[("owner", "alice")],
            "type=container",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 0);
    w.expect(
        404,
        "GET",
        "/packages/{owner}",
        &[("owner", "nobody")],
        "",
        None,
        a,
    )
    .await;

    let r = w
        .expect(200, "GET", "/packages/{owner}/{type}/{name}", &pkg, "", None, b)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 2);
    w.expect(
        404,
        "GET",
        "/packages/{owner}/{type}/{name}",
        &[("owner", "alice"), ("type", "generic"), ("name", "missing")],
        "",
        None,
        b,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/packages/{owner}/{type}/{name}/-/latest",
            &pkg,
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["version"], "1.1");
    let r = w
        .expect(
            200,
            "GET",
            "/packages/{owner}/{type}/{name}/{version}",
            &ver("1.0"),
            "",
            None,
            b,
        )
        .await;
    assert!(
        body(&r)["html_url"]
            .as_str()
            .unwrap()
            .ends_with("/alice/-/packages/generic/tool/1.0")
    );
    let r = w
        .expect(
            200,
            "GET",
            "/packages/{owner}/{type}/{name}/{version}/files",
            &ver("1.0"),
            "",
            None,
            b,
        )
        .await;
    let files = body(&r);
    assert_eq!(files[0]["name"], "tool.bin");
    assert_eq!(files[0]["size"], 3);
    assert_eq!(files[0]["sha256"].as_str().unwrap().len(), 64);

    // Linking needs a repository of the owner and the right to publish.
    let link = [
        ("owner", "alice"),
        ("type", "generic"),
        ("name", "tool"),
        ("repo_name", "demo"),
    ];
    w.expect(
        403,
        "POST",
        "/packages/{owner}/{type}/{name}/-/link/{repo_name}",
        &link,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        201,
        "POST",
        "/packages/{owner}/{type}/{name}/-/link/{repo_name}",
        &link,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/packages/{owner}/{type}/{name}/{version}",
            &ver("1.0"),
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["repository"]["full_name"], "alice/demo");
    w.expect(
        201,
        "POST",
        "/packages/{owner}/{type}/{name}/-/unlink",
        &pkg,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/packages/{owner}/{type}/{name}/{version}",
            &ver("1.0"),
            "",
            None,
            a,
        )
        .await;
    assert!(body(&r)["repository"].is_null());

    // Deleting: only those who may publish.
    w.expect(
        403,
        "DELETE",
        "/packages/{owner}/{type}/{name}/{version}",
        &ver("1.0"),
        "",
        None,
        b,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/packages/{owner}/{type}/{name}/{version}",
        &ver("1.0"),
        "",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/packages/{owner}/{type}/{name}/{version}",
        &ver("1.0"),
        "",
        None,
        a,
    )
    .await;
}
