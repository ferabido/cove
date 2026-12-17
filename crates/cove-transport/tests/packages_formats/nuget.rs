//! NuGet: service index, push, restore (flat container), registrations, search, delete.

use serde_json::Value;

use crate::formats::*;

const NUSPEC: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://schemas.microsoft.com/packaging/2013/05/nuspec.xsd">
  <metadata>
    <id>Acme.Tools</id><version>1.2</version><authors>Acme, Bob</authors>
    <description>Tools</description><tags>a b</tags>
    <dependencies><group targetFramework="net8.0"><dependency id="Newtonsoft.Json" version="[13.0.1,)" /></group></dependencies>
  </metadata>
</package>"#;

fn nupkg() -> Vec<u8> {
    zip(&[
        ("Acme.Tools.nuspec", NUSPEC.as_bytes()),
        ("lib/net8.0/Acme.Tools.dll", b"MZ"),
    ])
}

#[tokio::test]
async fn nuget_packages_are_pushed_restored_and_searched() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/nuget";
    let nupkg = nupkg();
    let (ct, body) = multipart(&[("package", Some("package.nupkg"), nupkg.as_slice())]);

    let index: Value = client
        .get(&format!("{base}/index.json"))
        .await
        .assert_status(200)
        .json();
    let kinds: Vec<&str> = index["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["@type"].as_str().unwrap())
        .collect();
    for needed in [
        "PackagePublish/2.0.0",
        "SearchQueryService",
        "RegistrationsBaseUrl/3.6.0",
        "PackageBaseAddress/3.0.0",
    ] {
        assert!(kinds.contains(&needed), "{needed} in {kinds:?}");
    }
    let publish = index["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["@type"] == "PackagePublish/2.0.0")
        .unwrap();
    assert!(
        publish["@id"]
            .as_str()
            .unwrap()
            .ends_with("/api/packages/alice/nuget")
    );

    // dotnet nuget push: PUT with the key as X-NuGet-ApiKey (a token) or Basic.
    let token = make_token(&server, "alice", "write:package").await;
    let push = |ct: &str, body: Vec<u8>| {
        client
            .reqwest()
            .put(client.url(base))
            .header("content-type", ct.to_owned())
            .body(body)
    };
    client.send(push(&ct, body.clone())).await.assert_status(401);
    client
        .send(push(&ct, body.clone()).header("X-NuGet-ApiKey", "bad"))
        .await
        .assert_status(401);
    put_ct(&server, "bob", base, &ct, body.clone())
        .await
        .assert_status(403);
    client
        .send(push(&ct, body.clone()).header("X-NuGet-ApiKey", token))
        .await
        .assert_status(201);
    put_ct(&server, "alice", base, &ct, body).await.assert_status(409);
    let (ct, junk) = multipart(&[("package", Some("package.nupkg"), b"not a zip".as_slice())]);
    put_ct(&server, "alice", base, &ct, junk).await.assert_status(400);

    // Restore: versions (normalized, lowercase id), the package and its nuspec.
    let versions: Value = client
        .get(&format!("{base}/package/acme.tools/index.json"))
        .await
        .assert_status(200)
        .json();
    assert_eq!(versions["versions"][0], "1.2.0");
    let got = client
        .get(&format!("{base}/package/acme.tools/1.2.0/acme.tools.1.2.0.nupkg"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), nupkg.as_slice());
    let spec = client
        .get(&format!("{base}/package/acme.tools/1.2.0/acme.tools.nuspec"))
        .await
        .assert_status(200)
        .text();
    assert!(spec.contains("<id>Acme.Tools</id>"));
    client
        .get(&format!("{base}/package/acme.tools/1.2/acme.tools.1.2.0.nupkg"))
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/package/acme.tools/9.0.0/acme.tools.9.0.0.nupkg"))
        .await
        .assert_status(404);

    // Registration with dependency groups.
    let registration: Value = client
        .get(&format!("{base}/registration/acme.tools/index.json"))
        .await
        .assert_status(200)
        .json();
    let leaf = &registration["items"][0]["items"][0];
    let entry = &leaf["catalogEntry"];
    assert_eq!(entry["id"], "Acme.Tools");
    assert_eq!(entry["version"], "1.2.0");
    assert_eq!(entry["dependencyGroups"][0]["targetFramework"], "net8.0");
    assert_eq!(
        entry["dependencyGroups"][0]["dependencies"][0]["id"],
        "Newtonsoft.Json"
    );
    assert_eq!(
        entry["dependencyGroups"][0]["dependencies"][0]["range"],
        "[13.0.1,)"
    );
    assert!(
        leaf["packageContent"]
            .as_str()
            .unwrap()
            .ends_with("/package/acme.tools/1.2.0/acme.tools.1.2.0.nupkg")
    );
    let single: Value = client
        .get(&format!("{base}/registration/acme.tools/1.2.0.json"))
        .await
        .assert_status(200)
        .json();
    assert_eq!(single["catalogEntry"]["version"], "1.2.0");

    // Search.
    let found: Value = client.get(&format!("{base}/query?q=acme&take=5")).await.json();
    assert_eq!(found["totalHits"], 1);
    assert_eq!(found["data"][0]["id"], "Acme.Tools");
    assert_eq!(found["data"][0]["versions"][0]["version"], "1.2.0");
    let none: Value = client.get(&format!("{base}/query?q=zzz")).await.json();
    assert_eq!(none["totalHits"], 0);

    // Delete.
    delete(&server, "bob", &format!("{base}/Acme.Tools/1.2.0"))
        .await
        .assert_status(403);
    delete(&server, "alice", &format!("{base}/Acme.Tools/1.2.0"))
        .await
        .assert_status(204);
    client
        .get(&format!("{base}/package/acme.tools/index.json"))
        .await
        .assert_status(404);
}
