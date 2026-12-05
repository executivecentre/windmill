//! Local patch (local/PATCHES.md): commits what is deployed in a workspace to its git
//! repositories (workspace → repository), which the open-source deploy hooks of
//! `git_sync_oss.rs` leave out. Those hooks call `push_deployed` after each deploy; it queues
//! the push direction of `git_sync_oss_local_job.ts` for every repository whose filters the
//! deployed items pass.
//!
//! A failure here is logged and never returned: a deploy must not fail because its commit
//! could not be queued.

use regex::Regex;
use windmill_common::{
    error::Result,
    workspaces::{GitRepositorySettings, GitSyncSettings, ObjectType, WorkspaceGitSyncSettings},
    DB,
};

use super::{enqueue_job, job_args, raw, PULL_DEPLOY_MESSAGE};
use crate::DeployedObject;

/// How the CLI's `git-deploy` step names the object's kind, and the repository filter the kind
/// falls under. `None` for the kinds whose files do not sit at the object's own path (users,
/// groups, workspace settings, the encryption key, workspace dependencies, data table
/// migrations): they are not committed.
fn kind(obj: &DeployedObject) -> Option<(&'static str, ObjectType)> {
    Some(match obj {
        DeployedObject::Script { .. } => ("script", ObjectType::Script),
        DeployedObject::Flow { .. } => ("flow", ObjectType::Flow),
        DeployedObject::App { .. } => ("app", ObjectType::App),
        DeployedObject::RawApp { .. } => ("raw_app", ObjectType::App),
        DeployedObject::Folder { .. } => ("folder", ObjectType::Folder),
        DeployedObject::Resource { .. } => ("resource", ObjectType::Resource),
        DeployedObject::Variable { .. } => ("variable", ObjectType::Variable),
        DeployedObject::Schedule { .. } => ("schedule", ObjectType::Schedule),
        DeployedObject::ResourceType { .. } => ("resourcetype", ObjectType::ResourceType),
        DeployedObject::HttpTrigger { .. } => ("httptrigger", ObjectType::Trigger),
        DeployedObject::WebsocketTrigger { .. } => ("websockettrigger", ObjectType::Trigger),
        DeployedObject::KafkaTrigger { .. } => ("kafkatrigger", ObjectType::Trigger),
        DeployedObject::NatsTrigger { .. } => ("natstrigger", ObjectType::Trigger),
        DeployedObject::PostgresTrigger { .. } => ("postgrestrigger", ObjectType::Trigger),
        DeployedObject::MqttTrigger { .. } => ("mqtttrigger", ObjectType::Trigger),
        DeployedObject::AmqpTrigger { .. } => ("amqptrigger", ObjectType::Trigger),
        DeployedObject::SqsTrigger { .. } => ("sqstrigger", ObjectType::Trigger),
        DeployedObject::GcpTrigger { .. } => ("gcptrigger", ObjectType::Trigger),
        DeployedObject::AzureTrigger { .. } => ("azuretrigger", ObjectType::Trigger),
        DeployedObject::EmailTrigger { .. } => ("emailtrigger", ObjectType::Trigger),
        DeployedObject::User { .. }
        | DeployedObject::Group { .. }
        | DeployedObject::Settings { .. }
        | DeployedObject::Key { .. }
        | DeployedObject::WorkspaceDependencies { .. }
        | DeployedObject::DatatableMigration { .. } => return None,
    })
}

/// Whether `path` matches a filter pattern of the git sync settings: `*` is any run of
/// characters within a path segment, `**` any run at all.
fn glob_matches(pattern: &str, path: &str) -> bool {
    let mut re = String::from("^");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                re.push_str(".*");
            }
            '*' => re.push_str("[^/]*"),
            c => re.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    re.push('$');
    Regex::new(&re).is_ok_and(|re| re.is_match(path))
}

fn path_in_scope(filter: &GitSyncSettings, path: &str) -> bool {
    let any = |patterns: &[String]| patterns.iter().any(|p| glob_matches(p, path));
    let extra = filter.extra_include_path.as_deref().unwrap_or_default();
    any(&filter.include_path)
        && !any(filter.exclude_path.as_deref().unwrap_or_default())
        && (extra.is_empty() || any(extra))
}

/// The item the job is given for `obj`, or `None` when `repo` does not sync it. A path that
/// left the repository's scope (a rename out of it) is sent empty beside the path it had, so
/// the files it had there are removed.
fn deploy_item(
    repo: &GitRepositorySettings,
    filter: &GitSyncSettings,
    obj: &DeployedObject,
    message: Option<&str>,
) -> Option<serde_json::Value> {
    let (path_type, object_type) = kind(obj)?;
    let excluded = repo.exclude_types_override.as_deref().unwrap_or_default();
    if !filter.include_type.contains(&object_type) || excluded.contains(&object_type) {
        return None;
    }
    let in_scope = |path: &str| {
        obj.get_ignore_regex_filter()
            || match obj {
                // A folder is the file inside it, which is what the patterns are written for.
                DeployedObject::Folder { .. } => {
                    path_in_scope(filter, &format!("{path}/folder.meta.yaml"))
                }
                _ => path_in_scope(filter, path),
            }
    };
    let path = Some(obj.get_path()).filter(|p| in_scope(p));
    let parent_path = obj.get_parent_path().filter(|p| in_scope(p));
    if path.is_none() && parent_path.is_none() {
        return None;
    }
    Some(serde_json::json!({
        "path_type": path_type,
        "path": path.unwrap_or_default(),
        "parent_path": parent_path,
        "commit_msg": message,
    }))
}

/// The active admin of `w_id` the push runs as, who can read the repository's credential
/// whoever deploys: the one who turned automatic pull on, else the user who deployed, else the
/// one who has been an admin of the workspace longest. `None` in a workspace without an active
/// admin: the push then runs as the user who deployed, who needs to read the credential.
async fn push_admin(
    db: &DB,
    w_id: &str,
    enabled_by: Option<&str>,
    deployer_email: &str,
) -> Result<Option<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT u.username, u.email FROM usr u JOIN password p ON p.email = u.email
         WHERE u.workspace_id = $1 AND u.is_admin AND NOT u.disabled AND NOT p.disabled
         ORDER BY (u.email = $2) DESC NULLS LAST, (u.email = $3) DESC, u.created_at, u.username
         LIMIT 1",
    )
    .bind(w_id)
    .bind(enabled_by)
    .bind(deployer_email)
    .fetch_optional(db)
    .await?)
}

async fn try_push_deployed(
    db: &DB,
    w_id: &str,
    email: &str,
    created_by: &str,
    objs: &[DeployedObject],
    message: Option<&str>,
) -> Result<()> {
    if message == Some(PULL_DEPLOY_MESSAGE) {
        return Ok(());
    }
    let settings = sqlx::query_scalar::<_, Option<serde_json::Value>>(
        "SELECT git_sync FROM workspace_settings WHERE workspace_id = $1",
    )
    .bind(w_id)
    .fetch_optional(db)
    .await?
    .flatten();
    let Some(settings) =
        settings.and_then(|s| serde_json::from_value::<WorkspaceGitSyncSettings>(s).ok())
    else {
        return Ok(());
    };
    for repo in &settings.repositories {
        // Settings saved before each repository had its own filters keep them on the workspace.
        let filter = repo.settings.clone().unwrap_or_else(|| GitSyncSettings {
            include_path: settings.include_path.clone().unwrap_or_default(),
            include_type: settings.include_type.clone().unwrap_or_default(),
            exclude_path: settings.exclude_path.clone(),
            extra_include_path: settings.extra_include_path.clone(),
        });
        let items: Vec<_> = objs
            .iter()
            .filter_map(|obj| deploy_item(repo, &filter, obj, message))
            .collect();
        if items.is_empty() {
            continue;
        }
        let repo_path = repo.git_repo_resource_path.as_str();
        let enabled_by = repo
            .auto_pull
            .as_ref()
            .and_then(|a| a.enabled_by.as_deref());
        let admin = push_admin(db, w_id, enabled_by, email).await?;
        let (username, run_email) = admin.unwrap_or((created_by.to_string(), email.to_string()));
        let mut args = job_args(db, w_id, repo_path).await?;
        args.insert(
            "push_args".to_string(),
            raw(serde_json::json!({
                "items": items,
                "author_name": created_by,
                "author_email": email,
                "use_individual_branch": repo.use_individual_branch.unwrap_or(false),
                "group_by_folder": repo.group_by_folder.unwrap_or(false),
                "skip_secrets": !filter.include_type.contains(&ObjectType::Secret),
            }))?,
        );
        let job_id = enqueue_job(db, w_id, &username, &run_email, "git sync push", &args).await?;
        tracing::info!(
            "git sync push: {w_id}/{repo_path} commits {} deployed item(s) in job {job_id}",
            items.len()
        );
    }
    Ok(())
}

/// Queues the commit of `objs`, just deployed in `w_id` by `created_by` with `message`, to
/// every repository that syncs them. What an automatic pull deployed is left out.
pub async fn push_deployed(
    db: &DB,
    w_id: &str,
    email: &str,
    created_by: &str,
    objs: &[DeployedObject],
    message: Option<&str>,
) {
    if let Err(e) = try_push_deployed(db, w_id, email, created_by, objs, message).await {
        tracing::error!("git sync push: could not queue the commit of a deploy in {w_id}: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_star_stays_within_a_segment_and_double_star_does_not() {
        assert!(glob_matches("f/**", "f/team/script"));
        assert!(glob_matches("f/*/script", "f/team/script"));
        assert!(!glob_matches("f/*", "f/team/script"));
        assert!(!glob_matches("f/**", "u/alice/script"));
        assert!(glob_matches("f/a.b/**", "f/a.b/x"));
        assert!(!glob_matches("f/a.b/**", "f/aXb/x"));
    }
}
