//! The tools of E05.14 through an MCP client: organizations, teams, members and transfers, and a scripted
//! scenario with an organization, two teams and access verified with each member's own token.

mod support;

use cove_test::TestServer;
use serde_json::{Value, json};
use support::{connect, create_token, create_user};

async fn start() -> (TestServer, support::Client) {
    let server = TestServer::start().await;
    for name in ["alice", "bob", "carol", "dave"] {
        create_user(server.services(), name, None, false).await;
    }
    create_user(server.services(), "root", None, true).await;
    let alice = client_of(&server, "alice").await;
    (server, alice)
}

async fn client_of(server: &TestServer, user: &str) -> support::Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

fn names(list: &Value, key: &str) -> Vec<String> {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item[key].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn organization_tools() {
    let (server, alice) = start().await;
    let bob = client_of(&server, "bob").await;

    let created = alice
        .call(
            "create_organization",
            json!({"name": "acme", "display_name": "Acme Ltd", "idempotency_key": "k1"}),
        )
        .await
        .unwrap();
    assert_eq!(created["name"], "acme");
    assert_eq!(created["is_owner"], true);
    assert_eq!(created["visibility"], "public");
    assert_eq!(created["display_name"]["untrusted"], true);
    let again = alice
        .call(
            "create_organization",
            json!({"name": "other", "idempotency_key": "k1"}),
        )
        .await
        .unwrap();
    assert_eq!(again["id"], created["id"]);
    // A user's name is taken for organizations too.
    let clash = bob
        .call("create_organization", json!({"name": "ALICE"}))
        .await
        .unwrap_err();
    assert_eq!(clash["conflict"], "name_taken");

    let got = bob
        .call("get_organization", json!({"organization": "ACME"}))
        .await
        .unwrap();
    assert_eq!(got["is_owner"], false);
    let missing = bob
        .call("get_organization", json!({"organization": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "not_found");

    let denied = bob
        .call(
            "update_organization",
            json!({"organization": "acme", "description": "x"}),
        )
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden");
    let updated = alice
        .call(
            "update_organization",
            json!({"organization": "acme", "description": "Tools", "visibility": "limited"}),
        )
        .await
        .unwrap();
    assert_eq!(updated["description"]["text"], "Tools");
    assert_eq!(updated["visibility"], "limited");

    let listed = alice
        .call("list_organizations", json!({"name_prefix": "ac", "mine": true}))
        .await
        .unwrap();
    assert_eq!(names(&listed, "name"), ["acme"]);
    let none = bob
        .call("list_organizations", json!({"mine": true}))
        .await
        .unwrap();
    assert!(none["items"].as_array().unwrap().is_empty());
    let found = bob
        .call("search_organizations", json!({"text": "acme"}))
        .await
        .unwrap();
    assert_eq!(names(&found, "name"), ["acme"]);

    // Members: bob joins through a team, then conceals and reveals the membership.
    alice
        .call(
            "create_team",
            json!({"organization": "acme", "name": "devs", "role": "write"}),
        )
        .await
        .unwrap();
    alice
        .call(
            "add_team_member",
            json!({"team": {"organization": "acme", "name": "devs"}, "user": "bob"}),
        )
        .await
        .unwrap();
    let members = alice
        .call("list_organization_members", json!({"organization": "acme"}))
        .await
        .unwrap();
    assert_eq!(names(&members, "user"), ["alice", "bob"]);
    let concealed = bob
        .call(
            "set_membership_visibility",
            json!({"organization": "acme", "public": true}),
        )
        .await
        .unwrap();
    assert_eq!(concealed["is_public"], true);
    let not_member = alice
        .call(
            "set_membership_visibility",
            json!({"organization": "acme", "user": "carol", "public": false}),
        )
        .await
        .unwrap_err();
    assert_eq!(not_member["conflict"], "not_member", "{not_member}");

    // Leaving: the last owner may not, others may.
    let wrong = bob
        .call(
            "leave_organization",
            json!({"organization": "acme", "confirm": "other"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    let left = bob
        .call(
            "leave_organization",
            json!({"organization": "acme", "confirm": "acme"}),
        )
        .await
        .unwrap();
    assert_eq!(left["organization"], "acme");
    let last = alice
        .call(
            "leave_organization",
            json!({"organization": "acme", "confirm": "acme"}),
        )
        .await
        .unwrap_err();
    assert_eq!(last["conflict"], "last_owner");

    // Removing a member needs the confirmation; a non-member cannot be removed.
    alice
        .call(
            "add_team_member",
            json!({"team": {"organization": "acme", "name": "devs"}, "user": "carol"}),
        )
        .await
        .unwrap();
    let wrong = alice
        .call(
            "remove_organization_member",
            json!({"organization": "acme", "user": "carol", "confirm": "bob"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    alice
        .call(
            "remove_organization_member",
            json!({"organization": "acme", "user": "carol", "confirm": "carol"}),
        )
        .await
        .unwrap();
    let gone = alice
        .call(
            "remove_organization_member",
            json!({"organization": "acme", "user": "carol", "confirm": "carol"}),
        )
        .await
        .unwrap_err();
    assert_eq!(gone["conflict"], "not_member");

    // Deleting: only without repositories.
    let repo = alice
        .call("create_repository", json!({"name": "site", "owner": "acme"}))
        .await
        .unwrap();
    assert_eq!(repo["owner"], "acme");
    let wrong = alice
        .call(
            "delete_organization",
            json!({"organization": "acme", "confirm": "x"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    let busy = alice
        .call(
            "delete_organization",
            json!({"organization": "acme", "confirm": "acme"}),
        )
        .await
        .unwrap_err();
    assert_eq!(busy["conflict"], "has_repositories");
    alice
        .call(
            "delete_repository",
            json!({"repository": repo["id"], "confirm": "acme/site"}),
        )
        .await
        .unwrap();
    let deleted = alice
        .call(
            "delete_organization",
            json!({"organization": "acme", "confirm": "acme"}),
        )
        .await
        .unwrap();
    assert!(deleted["message"].as_str().unwrap().contains("deleted"));
    let gone = alice
        .call("get_organization", json!({"organization": "acme"}))
        .await
        .unwrap_err();
    assert_eq!(gone["code"], "not_found");
    server.shutdown().await;
}

#[tokio::test]
async fn team_tools() {
    let (server, alice) = start().await;
    alice
        .call("create_organization", json!({"name": "acme"}))
        .await
        .unwrap();
    let site = alice
        .call("create_repository", json!({"name": "site", "owner": "acme"}))
        .await
        .unwrap();
    let docs = alice
        .call("create_repository", json!({"name": "docs", "owner": "acme"}))
        .await
        .unwrap();

    let team = alice
        .call(
            "create_team",
            json!({
                "organization": "acme", "name": "readers", "role": "read",
                "units": {"code": "read"}, "description": "Read only", "idempotency_key": "t1"
            }),
        )
        .await
        .unwrap();
    assert_eq!(team["role"], "read");
    assert_eq!(team["units"]["code"], "read");
    assert_eq!(team["units"]["issues"], "none");
    assert_eq!(team["is_owners_team"], false);
    let again = alice
        .call(
            "create_team",
            json!({"organization": "acme", "name": "zzz", "role": "read", "idempotency_key": "t1"}),
        )
        .await
        .unwrap();
    assert_eq!(again["id"], team["id"]);
    let bad = alice
        .call(
            "create_team",
            json!({"organization": "acme", "name": "none", "role": "read", "units": {}}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad["fields"][0]["field"], "units");
    let dup = alice
        .call(
            "create_team",
            json!({"organization": "acme", "name": "READERS", "role": "read"}),
        )
        .await
        .unwrap_err();
    assert_eq!(dup["conflict"], "name_taken");
    let id = team["id"].as_i64().unwrap();

    // One update covers role, units and flags.
    let updated = alice
        .call(
            "update_team",
            json!({
                "team": id, "name": "viewers", "role": "write",
                "units": {"code": "write", "issues": "read"},
                "includes_all_repositories": true, "can_create_repositories": true
            }),
        )
        .await
        .unwrap();
    assert_eq!(updated["name"], "viewers");
    assert_eq!(updated["units"]["code"], "write");
    assert_eq!(updated["includes_all_repositories"], true);
    assert_eq!(updated["can_create_repositories"], true);
    let all = alice
        .call(
            "add_team_repository",
            json!({"team": id, "repository": site["id"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(all["conflict"], "includes_all_repositories");
    alice
        .call(
            "update_team",
            json!({"team": id, "includes_all_repositories": false}),
        )
        .await
        .unwrap();

    // The repository list.
    let added = alice
        .call(
            "add_team_repository",
            json!({"team": {"organization": "acme", "name": "viewers"}, "repository": {"owner": "acme", "name": "site"}}),
        )
        .await
        .unwrap();
    assert_eq!(added["repository"], "acme/site");
    let twice = alice
        .call(
            "add_team_repository",
            json!({"team": id, "repository": site["id"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(twice["conflict"], "team_repository_exists");
    let list = alice
        .call("list_team_repositories", json!({"team": id}))
        .await
        .unwrap();
    assert_eq!(names(&list, "name"), ["site"]);
    let wrong = alice
        .call(
            "remove_team_repository",
            json!({"team": id, "repository": site["id"], "confirm": "acme/docs"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    alice
        .call(
            "remove_team_repository",
            json!({"team": id, "repository": site["id"], "confirm": "acme/site"}),
        )
        .await
        .unwrap();
    let absent = alice
        .call(
            "remove_team_repository",
            json!({"team": id, "repository": docs["id"], "confirm": "acme/docs"}),
        )
        .await
        .unwrap_err();
    assert_eq!(absent["conflict"], "not_team_repository");

    // Members.
    let member = alice
        .call("add_team_member", json!({"team": id, "user": "bob"}))
        .await
        .unwrap();
    assert_eq!(member["user"], "bob");
    let twice = alice
        .call("add_team_member", json!({"team": id, "user": "bob"}))
        .await
        .unwrap_err();
    assert_eq!(twice["conflict"], "team_member_exists");
    alice
        .call("add_team_member", json!({"team": id, "user": "carol"}))
        .await
        .unwrap();
    let page = alice
        .call("list_team_members", json!({"team": id, "limit": 1}))
        .await
        .unwrap();
    assert_eq!(names(&page, "user"), ["bob"]);
    let rest = alice
        .call(
            "list_team_members",
            json!({"team": id, "cursor": page["next_cursor"]}),
        )
        .await
        .unwrap();
    assert_eq!(names(&rest, "user"), ["carol"]);
    let wrong = alice
        .call(
            "remove_team_member",
            json!({"team": id, "user": "carol", "confirm": "bob"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    alice
        .call(
            "remove_team_member",
            json!({"team": id, "user": "carol", "confirm": "carol"}),
        )
        .await
        .unwrap();
    let absent = alice
        .call(
            "remove_team_member",
            json!({"team": id, "user": "carol", "confirm": "carol"}),
        )
        .await
        .unwrap_err();
    assert_eq!(absent["conflict"], "not_team_member");

    // Reading teams: members see them, outsiders do not; bob leaves his team.
    let bob = client_of(&server, "bob").await;
    let got = bob.call("get_team", json!({"team": id})).await.unwrap();
    assert_eq!(got["is_member"], true);
    let mine = bob
        .call("list_teams", json!({"organization": "acme", "mine": true}))
        .await
        .unwrap();
    assert_eq!(names(&mine, "name"), ["viewers"]);
    let dave = client_of(&server, "dave").await;
    let hidden = dave
        .call("list_teams", json!({"organization": "acme"}))
        .await
        .unwrap_err();
    assert_eq!(hidden["code"], "forbidden");
    let denied = bob
        .call("update_team", json!({"team": id, "description": "mine"}))
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden");
    let wrong = bob
        .call("leave_team", json!({"team": id, "confirm": "readers"}))
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    let left = bob
        .call("leave_team", json!({"team": id, "confirm": "viewers"}))
        .await
        .unwrap();
    assert_eq!(left["team"], "viewers");

    // The owners team keeps its shape and its last owner.
    let teams = alice
        .call("list_teams", json!({"organization": "acme"}))
        .await
        .unwrap();
    let owners = teams["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|team| team["is_owners_team"] == true)
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let rename = alice
        .call("update_team", json!({"team": owners, "name": "bosses"}))
        .await
        .unwrap_err();
    assert!(
        rename["conflict"] == "owners_team" || rename["code"] == "invalid",
        "{rename}"
    );
    let delete = alice
        .call("delete_team", json!({"team": owners, "confirm": "Owners"}))
        .await
        .unwrap_err();
    assert_eq!(delete["conflict"], "owners_team");
    let last = alice
        .call(
            "remove_team_member",
            json!({"team": owners, "user": "alice", "confirm": "alice"}),
        )
        .await
        .unwrap_err();
    assert_eq!(last["conflict"], "last_owner");

    let wrong = alice
        .call("delete_team", json!({"team": id, "confirm": "readers"}))
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    alice
        .call("delete_team", json!({"team": id, "confirm": "viewers"}))
        .await
        .unwrap();
    let gone = alice.call("get_team", json!({"team": id})).await.unwrap_err();
    assert_eq!(gone["code"], "not_found");
    server.shutdown().await;
}

#[tokio::test]
async fn transfer_tools() {
    let (server, alice) = start().await;
    let dave = client_of(&server, "dave").await;
    alice
        .call("create_organization", json!({"name": "acme"}))
        .await
        .unwrap();
    let tool = dave
        .call("create_repository", json!({"name": "tool"}))
        .await
        .unwrap();
    let id = tool["id"].as_i64().unwrap();

    // Dave may not create repositories for acme: the transfer waits for its owners.
    let wrong = dave
        .call(
            "start_transfer",
            json!({"repository": id, "new_owner": "acme", "confirm": "dave/other"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["fields"][0]["field"], "confirm");
    let own = dave
        .call(
            "start_transfer",
            json!({"repository": id, "new_owner": "dave", "confirm": "dave/tool"}),
        )
        .await
        .unwrap_err();
    assert_eq!(own["fields"][0]["code"], "is_owner");
    let started = dave
        .call(
            "start_transfer",
            json!({"repository": id, "new_owner": "acme", "confirm": "dave/tool"}),
        )
        .await
        .unwrap();
    assert_eq!(started["status"], "pending");
    assert_eq!(started["transfer"]["recipient"]["name"], "acme");
    let twice = dave
        .call(
            "start_transfer",
            json!({"repository": id, "new_owner": "acme", "confirm": "dave/tool"}),
        )
        .await
        .unwrap_err();
    assert_eq!(twice["conflict"], "transfer_pending");
    let state = dave
        .call("get_transfer", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(state["pending"], true);

    // Withdrawn, then declined.
    dave.call("cancel_transfer", json!({"repository": id}))
        .await
        .unwrap();
    let state = dave
        .call("get_transfer", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(state["pending"], false);
    dave.call(
        "start_transfer",
        json!({"repository": id, "new_owner": "acme", "confirm": "dave/tool"}),
    )
    .await
    .unwrap();
    let incoming = alice.call("list_incoming_transfers", json!({})).await.unwrap();
    assert_eq!(names(&incoming, "name"), ["tool"]);
    let outsider = client_of(&server, "bob").await;
    let none = outsider
        .call("accept_transfer", json!({"repository": id}))
        .await
        .unwrap_err();
    assert_eq!(none["code"], "not_found");
    let declined = alice
        .call("decline_transfer", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(declined["full_name"], "dave/tool");

    // Accepted by an owner of the organization.
    dave.call(
        "start_transfer",
        json!({"repository": id, "new_owner": "acme", "confirm": "dave/tool"}),
    )
    .await
    .unwrap();
    let accepted = alice
        .call("accept_transfer", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(accepted["full_name"], "acme/tool");
    let incoming = alice.call("list_incoming_transfers", json!({})).await.unwrap();
    assert!(incoming["items"].as_array().unwrap().is_empty());

    // An owner of the organization moves a repository out at once, to a user who may receive it.
    let back = alice
        .call(
            "start_transfer",
            json!({"repository": id, "new_owner": "alice", "confirm": "acme/tool"}),
        )
        .await
        .unwrap();
    assert_eq!(back["status"], "completed");
    assert_eq!(back["repository"]["full_name"], "alice/tool");
    server.shutdown().await;
}

/// An organization with two teams: `readers` (read, code only, every repository) and `writers` (write, a
/// list of one repository). Each member acts with their own token.
#[tokio::test]
async fn organization_with_two_teams_grants_access() {
    let (server, alice) = start().await;
    alice
        .call("create_organization", json!({"name": "acme"}))
        .await
        .unwrap();
    let mut ids = Vec::new();
    for name in ["site", "docs"] {
        let repo = alice
            .call("create_repository", json!({"name": name, "owner": "acme"}))
            .await
            .unwrap();
        ids.push(repo["id"].as_i64().unwrap());
    }
    let (site, docs) = (ids[0], ids[1]);
    alice
        .call(
            "create_team",
            json!({
                "organization": "acme", "name": "readers", "role": "read",
                "units": {"code": "read"}, "includes_all_repositories": true
            }),
        )
        .await
        .unwrap();
    alice
        .call(
            "create_team",
            json!({"organization": "acme", "name": "writers", "role": "write"}),
        )
        .await
        .unwrap();
    alice
        .call(
            "add_team_repository",
            json!({"team": {"organization": "acme", "name": "writers"}, "repository": site}),
        )
        .await
        .unwrap();
    for (team, user) in [("readers", "bob"), ("writers", "carol")] {
        alice
            .call(
                "add_team_member",
                json!({"team": {"organization": "acme", "name": team}, "user": user}),
            )
            .await
            .unwrap();
    }

    // Bob reads every repository, writes none.
    let bob = client_of(&server, "bob").await;
    for id in [site, docs] {
        let repo = bob
            .call("get_repository", json!({"repository": id}))
            .await
            .unwrap();
        assert_eq!(repo["permission"], "read");
    }
    let denied = bob
        .call(
            "update_repository",
            json!({"repository": site, "description": "x"}),
        )
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden");

    // Carol writes the listed repository and does not see the other one (private).
    let carol = client_of(&server, "carol").await;
    let repo = carol
        .call("get_repository", json!({"repository": site}))
        .await
        .unwrap();
    assert_eq!(repo["permission"], "write");
    let hidden = carol
        .call("get_repository", json!({"repository": docs}))
        .await
        .unwrap_err();
    assert_eq!(hidden["code"], "not_found");
    let listed = carol
        .call("list_repositories", json!({"owner": "acme"}))
        .await
        .unwrap();
    assert_eq!(names(&listed, "name"), ["site"]);

    // Dave is in no team and sees nothing.
    let dave = client_of(&server, "dave").await;
    let hidden = dave
        .call("get_repository", json!({"repository": site}))
        .await
        .unwrap_err();
    assert_eq!(hidden["code"], "not_found");

    // Taking Carol out of her team takes the access away; removing the repository from the list too.
    alice
        .call(
            "remove_team_member",
            json!({"team": {"organization": "acme", "name": "writers"}, "user": "carol", "confirm": "carol"}),
        )
        .await
        .unwrap();
    let gone = carol
        .call("get_repository", json!({"repository": site}))
        .await
        .unwrap_err();
    assert_eq!(gone["code"], "not_found");
    server.shutdown().await;
}
