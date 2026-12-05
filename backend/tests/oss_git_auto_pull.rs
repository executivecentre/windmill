//! Local patch (local/PATCHES.md): what the open-source git sync must not do. An automatic
//! pull runs only as an active admin of the workspace, and a deploy is committed to the
//! repository only when it was authored in the workspace and the repository syncs it.
#![cfg(not(feature = "private"))]

use sqlx::{Pool, Postgres};
use windmill_common::{scripts::ScriptHash, workspaces::GitRepositorySettings};
use windmill_git_sync::{handle_deployment_metadata, reconcile_and_enqueue_pull, DeployedObject};

const WORKSPACE: &str = "ap-parent";

#[sqlx::test(fixtures("git_sync_autopull_identity"))]
async fn pull_is_refused_on_the_status_once_the_enabling_admin_is_revoked(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    for email in ["bob@windmill.dev", "dora@windmill.dev"] {
        let repo: GitRepositorySettings = serde_json::from_value(serde_json::json!({
            "git_repo_resource_path": "$res:u/alice/repo",
            "use_individual_branch": false,
            "group_by_folder": false,
            "auto_pull": { "enabled": true, "enabled_by": email }
        }))?;

        let job = reconcile_and_enqueue_pull(&db, WORKSPACE, &repo, "main", "abc123", None).await?;

        assert!(job.is_none(), "{email} must not run the pull");
        let status: serde_json::Value = sqlx::query_scalar(
            "SELECT git_sync->'repositories'->0->'auto_pull'->'last_pull_status'
             FROM workspace_settings WHERE workspace_id = $1",
        )
        .bind(WORKSPACE)
        .fetch_one(&db)
        .await?;
        assert_eq!(status["success"], false, "{status}");
        assert!(
            status["error"].as_str().unwrap_or_default().contains(email),
            "{status}"
        );
    }
    let jobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM v2_job WHERE workspace_id = $1")
        .bind(WORKSPACE)
        .fetch_one(&db)
        .await?;
    assert_eq!(jobs, 0);
    Ok(())
}

/// A deploy is committed to the repository only when the repository syncs the item, and never
/// when an automatic pull made it: that one came from the repository, and committing it back
/// would have every pull answered by a push.
#[sqlx::test(fixtures("git_sync_autopull_identity"))]
async fn deploy_queues_a_push_unless_out_of_scope_or_pulled(
    db: Pool<Postgres>,
) -> anyhow::Result<()> {
    sqlx::query(
        r#"UPDATE workspace_settings SET git_sync = jsonb_set(git_sync, '{repositories,0,settings}',
               '{"include_path":["f/**"],"include_type":["script"]}')
           WHERE workspace_id = $1"#,
    )
    .bind(WORKSPACE)
    .execute(&db)
    .await?;
    let deploys = [
        ("f/team/authored", "edited in the editor"),
        ("u/bob/out_of_scope", "edited in the editor"),
        ("f/team/pulled", "Pulled from git by automatic pull"),
    ];
    for (path, message) in deploys {
        handle_deployment_metadata(
            "bob@windmill.dev",
            "bob",
            &db,
            WORKSPACE,
            DeployedObject::Script {
                hash: ScriptHash(1),
                path: path.to_string(),
                parent_path: None,
            },
            Some(message.to_string()),
            false,
            None,
        )
        .await?;
    }

    let jobs: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT permissioned_as, args->'push_args' FROM v2_job WHERE workspace_id = $1",
    )
    .bind(WORKSPACE)
    .fetch_all(&db)
    .await?;
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    let (permissioned_as, push_args) = &jobs[0];
    // The admin who turned automatic pull on, so bob needs no access to the credential.
    assert_eq!(permissioned_as, "u/alice");
    assert_eq!(
        push_args["items"][0]["path"], "f/team/authored",
        "{push_args}"
    );
    assert_eq!(push_args["author_email"], "bob@windmill.dev", "{push_args}");
    Ok(())
}
