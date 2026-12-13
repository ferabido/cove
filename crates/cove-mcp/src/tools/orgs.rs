//! The `organizations` toolset, organizations and their members (E05.14): `list_organizations`,
//! `get_organization`, `create_organization`, `update_organization`, `delete_organization`,
//! `list_organization_members`, `remove_organization_member`, `leave_organization` and
//! `set_membership_visibility`; `search_organizations` belongs to `search`. The rules are in
//! `cove_core::orgs` and `cove_core::teams`; the tools translate.

use cove_core::discovery::{self, OrganizationSearch, Sort, SortOrder};
use cove_core::orgs::{
    self, CreateOrganization, OrgRef, OrgVisibility, Organization, OrganizationQuery, UpdateOrganization,
};
use cove_core::teams::{self, OrganizationMember, OrganizationMemberInput, SetMembershipVisibility};
use cove_core::users::UserRef;
use cove_core::{Access, Scope, ScopeCategory, UserId, idempotency};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::search::{OrderArg, SortArg};
use crate::tools::shared::check_confirm;
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Organization)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Organization)];

/// `list_organizations`.
pub const LIST_ORGANIZATIONS: ToolSpec = ToolSpec {
    name: "list_organizations",
    title: "List organizations",
    description: "List the organizations you may see, ordered by name, one page at a time. Filter by the start of the name (name_prefix) or mine (only those you belong to). Use search_organizations for free text.",
    toolset: "organizations",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_organization`.
pub const GET_ORGANIZATION: ToolSpec = ToolSpec {
    name: "get_organization",
    title: "Get an organization",
    description: "Get one organization by name or id: display name, description, website, visibility and whether you own it. Its repositories are list_repositories with owner; its teams are list_teams.",
    toolset: "organizations",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `create_organization`.
pub const CREATE_ORGANIZATION: ToolSpec = ToolSpec {
    name: "create_organization",
    title: "Create an organization",
    description: "Create an organization; you become its first owner (the owners team). The name is shared with users. Instances may limit this to administrators. Returns the organization.",
    toolset: "organizations",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `update_organization`.
pub const UPDATE_ORGANIZATION: ToolSpec = ToolSpec {
    name: "update_organization",
    title: "Update an organization",
    description: "Change an organization's name, display name, description, website or visibility; omitted fields stay. A rename keeps the old name as a redirect; a new visibility applies to its repositories at once. Owners only. Returns the organization.",
    toolset: "organizations",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_organization`.
pub const DELETE_ORGANIZATION: ToolSpec = ToolSpec {
    name: "delete_organization",
    title: "Delete an organization",
    description: "Delete an organization with its teams and memberships. It must own no repository: transfer or delete them first (conflict has_repositories). Give confirm with the organization's name. Owners only; nothing restores it.",
    toolset: "organizations",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_organization_members`.
pub const LIST_ORGANIZATION_MEMBERS: ToolSpec = ToolSpec {
    name: "list_organization_members",
    title: "List organization members",
    description: "List the members of an organization (users in one of its teams), ordered by name, one page at a time. Members and administrators see everyone; others see the public memberships only.",
    toolset: "organizations",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `remove_organization_member`.
pub const REMOVE_ORGANIZATION_MEMBER: ToolSpec = ToolSpec {
    name: "remove_organization_member",
    title: "Remove an organization member",
    description: "Take a user out of an organization and all its teams: they lose the access the teams gave. Give confirm with the user's name. Owners only. Fails for the last owner (conflict last_owner). add_team_member takes them back.",
    toolset: "organizations",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `leave_organization`.
pub const LEAVE_ORGANIZATION: ToolSpec = ToolSpec {
    name: "leave_organization",
    title: "Leave an organization",
    description: "Leave an organization and all its teams; you lose the access they gave and an owner has to add you again. Give confirm with the organization's name. The last owner cannot leave (conflict last_owner).",
    toolset: "organizations",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `set_membership_visibility`.
pub const SET_MEMBERSHIP_VISIBILITY: ToolSpec = ToolSpec {
    name: "set_membership_visibility",
    title: "Set a membership's visibility",
    description: "Make a membership of an organization public (everyone who sees the organization lists the user) or concealed (members only). Yourself by default; owners may conceal another member's.",
    toolset: "organizations",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `search_organizations`.
pub const SEARCH_ORGANIZATIONS: ToolSpec = ToolSpec {
    name: "search_organizations",
    title: "Search organizations",
    description: "Search the organizations you may see by text in the name or display name, sorted by name (default), updated or created time, one page at a time. Use list_organizations to filter by name prefix or membership.",
    toolset: "search",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_ORGANIZATIONS, list_organizations)
        .add(GET_ORGANIZATION, get_organization)
        .add(CREATE_ORGANIZATION, create_organization)
        .add(UPDATE_ORGANIZATION, update_organization)
        .add(DELETE_ORGANIZATION, delete_organization)
        .add(LIST_ORGANIZATION_MEMBERS, list_organization_members)
        .add(REMOVE_ORGANIZATION_MEMBER, remove_organization_member)
        .add(LEAVE_ORGANIZATION, leave_organization)
        .add(SET_MEMBERSHIP_VISIBILITY, set_membership_visibility)
        .add(SEARCH_ORGANIZATIONS, search_organizations);
}

/// An organization given by name or by id.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum OrgArg {
    /// The numeric id.
    Id(i64),
    /// The name (case does not matter; an old name of a renamed organization leads to it).
    Name(String),
}

impl From<OrgArg> for OrgRef {
    fn from(org: OrgArg) -> OrgRef {
        match org {
            OrgArg::Id(id) => OrgRef::Id(UserId::new(id)),
            OrgArg::Name(name) => OrgRef::Name(name),
        }
    }
}

/// Who sees an organization.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrgVisibilityArg {
    Public,
    Limited,
    Private,
}

impl From<OrgVisibilityArg> for OrgVisibility {
    fn from(value: OrgVisibilityArg) -> OrgVisibility {
        match value {
            OrgVisibilityArg::Public => OrgVisibility::Public,
            OrgVisibilityArg::Limited => OrgVisibility::Limited,
            OrgVisibilityArg::Private => OrgVisibility::Private,
        }
    }
}

impl From<OrgVisibility> for OrgVisibilityArg {
    fn from(value: OrgVisibility) -> OrgVisibilityArg {
        match value {
            OrgVisibility::Public => OrgVisibilityArg::Public,
            OrgVisibility::Limited => OrgVisibilityArg::Limited,
            OrgVisibility::Private => OrgVisibilityArg::Private,
        }
    }
}

/// An organization.
#[derive(Debug, Serialize, JsonSchema)]
pub struct OrganizationView {
    /// The stable id.
    pub id: i64,
    /// The name (shared with users, unique without regard to case).
    pub name: String,
    /// The display name (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Untrusted>,
    /// The description (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Untrusted>,
    /// The website (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub website: Option<Untrusted>,
    /// `public` (everyone), `limited` (signed-in users) or `private` (members and administrators).
    pub visibility: OrgVisibilityArg,
    /// Whether you own it.
    pub is_owner: bool,
    /// When it was created (RFC 3339, UTC).
    pub created_at: String,
    /// When its settings last changed (RFC 3339, UTC).
    pub updated_at: String,
}

impl ToolOutput for OrganizationView {}

impl From<Organization> for OrganizationView {
    fn from(org: Organization) -> OrganizationView {
        OrganizationView {
            id: org.id.get(),
            display_name: Untrusted::non_empty(&org.display_name),
            description: Untrusted::non_empty(&org.description),
            website: Untrusted::non_empty(&org.website),
            name: org.name,
            visibility: org.visibility.into(),
            is_owner: org.is_owner,
            created_at: org.created_at.to_string(),
            updated_at: org.updated_at.to_string(),
        }
    }
}

/// A member of an organization.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MemberView {
    /// The user's id.
    pub user_id: i64,
    /// The user's name.
    pub user: String,
    /// The user's display name (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Untrusted>,
    /// Whether the membership is listed for everyone who sees the organization.
    pub is_public: bool,
    /// Whether the user is in the owners team.
    pub is_owner: bool,
    /// When the user joined (RFC 3339, UTC).
    pub created_at: String,
}

impl ToolOutput for MemberView {}

impl From<OrganizationMember> for MemberView {
    fn from(member: OrganizationMember) -> MemberView {
        MemberView {
            user_id: member.id.get(),
            display_name: Untrusted::non_empty(&member.display_name),
            user: member.name,
            is_public: member.is_public,
            is_owner: member.is_owner,
            created_at: member.created_at.to_string(),
        }
    }
}

/// Input of `list_organizations`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListOrganizationsInput {
    /// Only organizations whose name starts with this text (case does not matter).
    #[serde(default)]
    pub name_prefix: Option<String>,
    /// Only organizations you belong to (are in one of their teams); false when omitted.
    #[serde(default)]
    pub mine: Option<bool>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most organizations on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `get_organization`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetOrganizationInput {
    /// The organization: the name or the numeric id.
    pub organization: OrgArg,
}

/// Input of `create_organization`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateOrganizationInput {
    /// The name: ASCII letters, digits, `-`, `_` and `.`; unique among users and organizations.
    pub name: String,
    /// The first owner: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub owner: Option<UserArg>,
    /// The display name.
    #[serde(default)]
    pub display_name: Option<String>,
    /// The description.
    #[serde(default)]
    pub description: Option<String>,
    /// The website, an http or https URL.
    #[serde(default)]
    pub website: Option<String>,
    /// `public` (default), `limited` or `private`.
    #[serde(default)]
    pub visibility: Option<OrgVisibilityArg>,
    /// A string you choose (at most 64 characters). A repeat of this call with the same key within 24
    /// hours returns the first organization instead of creating another.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// Input of `update_organization`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateOrganizationInput {
    /// The organization: the name or the numeric id.
    pub organization: OrgArg,
    /// A new name; the old one stays as a redirect.
    #[serde(default)]
    pub name: Option<String>,
    /// A new display name; an empty string removes it.
    #[serde(default)]
    pub display_name: Option<String>,
    /// A new description; an empty string removes it.
    #[serde(default)]
    pub description: Option<String>,
    /// A new website; an empty string removes it.
    #[serde(default)]
    pub website: Option<String>,
    /// `public`, `limited` or `private`.
    #[serde(default)]
    pub visibility: Option<OrgVisibilityArg>,
}

/// Input of `delete_organization` and `leave_organization`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrganizationConfirmInput {
    /// The organization: the name or the numeric id.
    pub organization: OrgArg,
    /// The organization's name (or the id you gave), to confirm which one. A wrong name changes nothing.
    pub confirm: String,
}

/// Input of `list_organization_members`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListOrganizationMembersInput {
    /// The organization: the name or the numeric id.
    pub organization: OrgArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most members on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `remove_organization_member`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveOrganizationMemberInput {
    /// The organization: the name or the numeric id.
    pub organization: OrgArg,
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
    /// The user's name (or the id you gave), to confirm whose membership ends. A wrong name changes nothing.
    pub confirm: String,
}

/// Input of `set_membership_visibility`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetMembershipVisibilityInput {
    /// The organization: the name or the numeric id.
    pub organization: OrgArg,
    /// True lists the membership publicly, false conceals it.
    pub public: bool,
    /// The member: the name or the numeric id; yourself when omitted.
    #[serde(default)]
    pub user: Option<UserArg>,
}

/// Input of `search_organizations`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchOrganizationsInput {
    /// Text the name or display name contains (case does not matter, at most 100 characters); omit for
    /// every organization you may see.
    #[serde(default)]
    pub text: Option<String>,
    /// `name` (default), `updated` or `created`.
    #[serde(default)]
    pub sort: Option<SortArg>,
    /// `asc` or `desc`; ascending for names, newest first for times when omitted.
    #[serde(default)]
    pub order: Option<OrderArg>,
    /// The next_cursor of the previous page; omit for the first page. Keep text, sort and order the same.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most results on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// The result of the tools that end a membership or delete an organization.
#[derive(Debug, Serialize, JsonSchema)]
pub struct OrganizationChanged {
    /// The organization's name.
    pub organization: String,
    /// The user whose membership ended; absent for `leave_organization` and `delete_organization`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// What happened and how to undo it.
    pub message: String,
}

impl ToolOutput for OrganizationChanged {}

async fn list_organizations(
    call: ToolCall,
    input: ListOrganizationsInput,
) -> Result<Listing<OrganizationView>, ToolError> {
    let query = OrganizationQuery {
        name_prefix: input.name_prefix,
        mine: input.mine.unwrap_or(false),
    };
    call.page(
        input.cursor,
        input.limit,
        |page| orgs::list_organizations(call.ctx(), call.actor(), query.clone(), page),
        OrganizationView::from,
    )
    .await
}

async fn get_organization(
    call: ToolCall,
    input: GetOrganizationInput,
) -> Result<OrganizationView, ToolError> {
    let org = orgs::get_organization(call.ctx(), call.actor(), input.organization.into()).await?;
    call.set_target(format!("organization:{}", org.id.get()));
    Ok(org.into())
}

async fn create_organization(
    call: ToolCall,
    input: CreateOrganizationInput,
) -> Result<OrganizationView, ToolError> {
    const TOOL: &str = "create_organization";
    if let Some(key) = &input.idempotency_key
        && let Some(id) = idempotency::find(call.ctx(), call.actor(), TOOL, key).await?
    {
        match orgs::get_organization(call.ctx(), call.actor(), OrgRef::Id(UserId::new(id))).await {
            Ok(org) => return Ok(org.into()),
            // Deleted since: the key no longer stands for an organization; create it again.
            Err(cove_core::Error::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let org = orgs::create_organization(
        call.ctx(),
        call.actor(),
        CreateOrganization {
            owner: input.owner.map(UserRef::from),
            name: input.name,
            display_name: input.display_name,
            description: input.description,
            website: input.website,
            visibility: input.visibility.map(OrgVisibility::from).unwrap_or_default(),
        },
    )
    .await?;
    if let Some(key) = &input.idempotency_key {
        idempotency::remember(call.ctx(), call.actor(), TOOL, key, org.id.get()).await?;
    }
    call.set_target(format!("organization:{}", org.id.get()));
    Ok(org.into())
}

async fn update_organization(
    call: ToolCall,
    input: UpdateOrganizationInput,
) -> Result<OrganizationView, ToolError> {
    let mut change = UpdateOrganization::of(OrgRef::from(input.organization));
    change.name = input.name;
    change.display_name = input.display_name;
    change.description = input.description;
    change.website = input.website;
    change.visibility = input.visibility.map(OrgVisibility::from);
    let org = orgs::update_organization(call.ctx(), call.actor(), change).await?;
    call.set_target(format!("organization:{}", org.id.get()));
    Ok(org.into())
}

async fn delete_organization(
    call: ToolCall,
    input: OrganizationConfirmInput,
) -> Result<OrganizationChanged, ToolError> {
    let org = orgs::get_organization(call.ctx(), call.actor(), input.organization.into()).await?;
    check_confirm(&input.confirm, &org.name)?;
    call.set_target(format!("organization:{}", org.id.get()));
    orgs::delete_organization(call.ctx(), call.actor(), OrgRef::Id(org.id)).await?;
    Ok(OrganizationChanged {
        message: format!(
            "{} is deleted with its teams and memberships. Nothing restores it; create_organization makes a new one.",
            org.name
        ),
        organization: org.name,
        user: None,
    })
}

async fn list_organization_members(
    call: ToolCall,
    input: ListOrganizationMembersInput,
) -> Result<Listing<MemberView>, ToolError> {
    let org = OrgRef::from(input.organization);
    call.page(
        input.cursor,
        input.limit,
        |page| teams::list_organization_members(call.ctx(), call.actor(), org.clone(), page),
        MemberView::from,
    )
    .await
}

async fn remove_organization_member(
    call: ToolCall,
    input: RemoveOrganizationMemberInput,
) -> Result<OrganizationChanged, ToolError> {
    let org = orgs::get_organization(call.ctx(), call.actor(), input.organization.into()).await?;
    let label = match &input.user {
        UserArg::Name(name) => name.clone(),
        UserArg::Id(id) => id.to_string(),
    };
    check_confirm(&input.confirm, &label)?;
    call.set_target(format!("organization:{}", org.id.get()));
    teams::remove_organization_member(
        call.ctx(),
        call.actor(),
        OrganizationMemberInput {
            org: OrgRef::Id(org.id),
            user: input.user.into(),
        },
    )
    .await?;
    Ok(OrganizationChanged {
        message: format!(
            "{label} is no longer a member of {} and has left all its teams. add_team_member takes them back.",
            org.name
        ),
        organization: org.name,
        user: Some(label),
    })
}

async fn leave_organization(
    call: ToolCall,
    input: OrganizationConfirmInput,
) -> Result<OrganizationChanged, ToolError> {
    let org = orgs::get_organization(call.ctx(), call.actor(), input.organization.into()).await?;
    check_confirm(&input.confirm, &org.name)?;
    call.set_target(format!("organization:{}", org.id.get()));
    teams::leave_organization(call.ctx(), call.actor(), OrgRef::Id(org.id)).await?;
    Ok(OrganizationChanged {
        message: format!(
            "You left {} and all its teams. An owner of the organization has to add you again.",
            org.name
        ),
        organization: org.name,
        user: None,
    })
}

async fn set_membership_visibility(
    call: ToolCall,
    input: SetMembershipVisibilityInput,
) -> Result<MemberVisibility, ToolError> {
    let org = orgs::get_organization(call.ctx(), call.actor(), input.organization.into()).await?;
    call.set_target(format!("organization:{}", org.id.get()));
    teams::set_membership_visibility(
        call.ctx(),
        call.actor(),
        SetMembershipVisibility {
            org: OrgRef::Id(org.id),
            user: input.user.map(UserRef::from),
            public: input.public,
        },
    )
    .await?;
    Ok(MemberVisibility {
        organization: org.name,
        is_public: input.public,
    })
}

/// The result of `set_membership_visibility`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MemberVisibility {
    /// The organization's name.
    pub organization: String,
    /// Whether the membership is public now.
    pub is_public: bool,
}

impl ToolOutput for MemberVisibility {}

async fn search_organizations(
    call: ToolCall,
    input: SearchOrganizationsInput,
) -> Result<Listing<OrganizationView>, ToolError> {
    let query = OrganizationSearch {
        text: input.text,
        sort: input.sort.map(Sort::from).unwrap_or_default(),
        order: input.order.map(SortOrder::from),
    };
    call.page(
        input.cursor,
        input.limit,
        |page| discovery::search_organizations(call.ctx(), call.actor(), query.clone(), page),
        OrganizationView::from,
    )
    .await
}
