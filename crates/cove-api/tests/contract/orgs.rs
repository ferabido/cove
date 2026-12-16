//! Collaborators, deploy keys, organizations, members and teams (E09.6).

use serde_json::json;

use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let root = w.root.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let rt = Auth::Token(&root);
    let demo = [("owner", "alice"), ("repo", "demo")];

    // Collaborators.
    w.expect(
        204,
        "PUT",
        "/repos/{owner}/{repo}/collaborators/{collaborator}",
        &[("owner", "alice"), ("repo", "demo"), ("collaborator", "bob")],
        "",
        Some(json!({"permission": "write"})),
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/collaborators",
            &demo,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["login"], "bob");
    w.expect(
        204,
        "GET",
        "/repos/{owner}/{repo}/collaborators/{collaborator}",
        &[("owner", "alice"), ("repo", "demo"), ("collaborator", "bob")],
        "",
        None,
        a,
    )
    .await;
    // Putting again changes the role.
    w.expect(
        204,
        "PUT",
        "/repos/{owner}/{repo}/collaborators/{collaborator}",
        &[("owner", "alice"), ("repo", "demo"), ("collaborator", "bob")],
        "",
        Some(json!({"permission": "read"})),
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/collaborators/{collaborator}/permission",
            &[("owner", "alice"), ("repo", "demo"), ("collaborator", "bob")],
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["permission"], "read");
    assert_eq!(body(&r)["user"]["login"], "bob");
    // A user may ask about themself; a collaborator may not list the others.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/collaborators/{collaborator}/permission",
            &[("owner", "alice"), ("repo", "demo"), ("collaborator", "alice")],
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["permission"], "admin");
    assert_eq!(body(&r)["role_name"], "owner");
    let r = w
        .send("GET", "/repos/{owner}/{repo}/collaborators", &demo, "", None, b)
        .await;
    assert_eq!(r.status(), 403);
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/collaborators/{collaborator}",
        &[("owner", "alice"), ("repo", "demo"), ("collaborator", "bob")],
        "",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/collaborators/{collaborator}",
        &[("owner", "alice"), ("repo", "demo"), ("collaborator", "bob")],
        "",
        None,
        a,
    )
    .await;

    // Deploy keys.
    let key = crate::ssh_key_line();
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/keys",
            &demo,
            "",
            Some(json!({"title": "ci", "key": key, "read_only": true})),
            a,
        )
        .await;
    let key_id = body(&r)["id"].as_i64().unwrap().to_string();
    assert_eq!(body(&r)["read_only"], true);
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/keys", &demo, "", None, a)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    let with_id = [("owner", "alice"), ("repo", "demo"), ("id", key_id.as_str())];
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/keys/{id}",
            &with_id,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["title"], "ci");
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/keys/{id}",
        &with_id,
        "",
        None,
        a,
    )
    .await;

    // Organizations.
    let r = w
        .expect(
            201,
            "POST",
            "/orgs",
            &[],
            "",
            Some(json!({"username": "ops", "full_name": "Operations", "visibility": "limited"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["name"], "ops");
    assert_eq!(body(&r)["visibility"], "limited");
    let r = w.expect(200, "GET", "/orgs", &[], "", None, a).await;
    assert!(body(&r).as_array().unwrap().len() >= 2);
    let r = w.expect(200, "GET", "/user/orgs", &[], "", None, a).await;
    assert_eq!(body(&r).as_array().unwrap().len(), 2);
    let r = w
        .expect(200, "GET", "/orgs/{org}", &[("org", "ops")], "", None, a)
        .await;
    assert_eq!(body(&r)["full_name"], "Operations");
    let r = w
        .expect(
            200,
            "PATCH",
            "/orgs/{org}",
            &[("org", "ops")],
            "",
            Some(json!({"description": "run things", "visibility": "public"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["description"], "run things");
    w.expect(
        204,
        "POST",
        "/orgs/{org}/rename",
        &[("org", "ops")],
        "",
        Some(json!({"new_name": "operations"})),
        a,
    )
    .await;
    let ops = [("org", "operations")];

    // Teams and members.
    let r = w
        .expect(
            201,
            "POST",
            "/orgs/{org}/teams",
            &ops,
            "",
            Some(
                json!({"name": "devs", "permission": "write", "description": "developers",
                "units": ["repo.code", "repo.issues", "repo.pulls"]}),
            ),
            a,
        )
        .await;
    let team = body(&r);
    assert_eq!(team["permission"], "write");
    assert_eq!(team["units_map"]["repo.code"], "write");
    let id = team["id"].as_i64().unwrap().to_string();
    let team_vars = [("id", id.as_str())];
    let r = w.expect(200, "GET", "/orgs/{org}/teams", &ops, "", None, a).await;
    let names: Vec<_> = body(&r)
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(names.contains(&"Owners".to_owned()) || names.iter().any(|n| n.eq_ignore_ascii_case("owners")));
    w.expect(200, "GET", "/teams/{id}", &team_vars, "", None, a).await;
    let r = w
        .expect(
            200,
            "PATCH",
            "/teams/{id}",
            &team_vars,
            "",
            Some(json!({"name": "developers", "description": "all of them", "permission": "write"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["name"], "developers");
    let member = [("id", id.as_str()), ("username", "bob")];
    w.expect(204, "PUT", "/teams/{id}/members/{username}", &member, "", None, a)
        .await;
    let r = w
        .expect(200, "GET", "/teams/{id}/members", &team_vars, "", None, a)
        .await;
    assert_eq!(body(&r)[0]["login"], "bob");
    let r = w
        .expect(200, "GET", "/teams/{id}/members/{username}", &member, "", None, a)
        .await;
    assert_eq!(body(&r)["login"], "bob");
    let r = w
        .expect(200, "GET", "/orgs/{org}/members", &ops, "", None, a)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 2);
    w.expect(
        204,
        "GET",
        "/orgs/{org}/members/{username}",
        &[("org", "operations"), ("username", "bob")],
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/users/{username}/orgs/{org}/permissions",
            &[("org", "operations"), ("username", "bob")],
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["is_owner"], false);
    assert_eq!(body(&r)["can_read"], true);
    // Bob conceals and shows his membership.
    let bob_member = [("org", "operations"), ("username", "bob")];
    w.expect(
        404,
        "GET",
        "/orgs/{org}/public_members/{username}",
        &bob_member,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "PUT",
        "/orgs/{org}/public_members/{username}",
        &bob_member,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        204,
        "GET",
        "/orgs/{org}/public_members/{username}",
        &bob_member,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(200, "GET", "/orgs/{org}/public_members", &ops, "", None, rt)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    w.expect(
        204,
        "DELETE",
        "/orgs/{org}/public_members/{username}",
        &bob_member,
        "",
        None,
        b,
    )
    .await;

    // A repository of the organization, given to the team.
    w.expect(
        201,
        "POST",
        "/orgs/{org}/repos",
        &ops,
        "",
        Some(json!({"name": "svc", "private": true})),
        a,
    )
    .await;
    let team_repo = [("id", id.as_str()), ("org", "operations"), ("repo", "svc")];
    w.expect(
        404,
        "GET",
        "/teams/{id}/repos/{org}/{repo}",
        &team_repo,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "PUT",
        "/teams/{id}/repos/{org}/{repo}",
        &team_repo,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        200,
        "GET",
        "/teams/{id}/repos/{org}/{repo}",
        &team_repo,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(200, "GET", "/teams/{id}/repos", &team_vars, "", None, a)
        .await;
    assert_eq!(body(&r)[0]["full_name"], "operations/svc");
    // Bob, in the team, sees the private repository.
    let r = w
        .send(
            "GET",
            "/repos/{owner}/{repo}",
            &[("owner", "operations"), ("repo", "svc")],
            "",
            None,
            b,
        )
        .await;
    assert_eq!(r.status(), 200);
    w.expect(
        204,
        "DELETE",
        "/teams/{id}/repos/{org}/{repo}",
        &team_repo,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/teams/{id}/members/{username}",
        &member,
        "",
        None,
        a,
    )
    .await;
    // Removing the last team membership ends the membership; a second one is added to remove the user
    // from the organization itself.
    w.expect(204, "PUT", "/teams/{id}/members/{username}", &member, "", None, a)
        .await;
    w.expect(
        204,
        "DELETE",
        "/orgs/{org}/members/{username}",
        &bob_member,
        "",
        None,
        a,
    )
    .await;
    w.expect(204, "DELETE", "/teams/{id}", &team_vars, "", None, a)
        .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}",
        &[("owner", "operations"), ("repo", "svc")],
        "",
        None,
        a,
    )
    .await;
    w.expect(204, "DELETE", "/orgs/{org}", &ops, "", None, a).await;
}
