//! Local patch (local/PATCHES.md): git sync in both directions, which the open-source
//! `git_sync_oss.rs` leaves out. `git_sync_oss.rs` declares this module.
//!
//! Repository → workspace is here: the server's poller (`poll_git_auto_pull` in
//! `src/monitor.rs`) reads a tracked branch's head and hands it to
//! `reconcile_and_enqueue_pull`, which runs `git_sync_oss_local_job.ts` as the admin who turned
//! automatic pull on. That job adds and updates workspace items and never deletes one, unlike
//! the hub script the settings page's "Pull from repo" runs. Workspace → repository is
//! `deploy_push`.
//!
//! Nothing here hooks into the worker: a pull's outcome is read back on a later poll.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::value::RawValue;
use uuid::Uuid;
use windmill_common::{
    auth::fetch_authed_from_permissioned_as,
    error::{Error, Result},
    jobs::{JobPayload, RawCode},
    scripts::ScriptLang,
    users::username_to_permissioned_as,
    utils::{get_instance_uid, GIT_SEM_VERSION},
    workspaces::{AutoPullStatus, GitRepositorySettings},
    DB,
};
use windmill_queue::{push, PushArgs, PushIsolationLevel};

#[path = "git_sync_oss_local_push.rs"]
pub mod deploy_push;

/// The code of both jobs, pull and push. A pull never deletes from the workspace: see the file.
const JOB_SCRIPT: &str = include_str!("git_sync_oss_local_job.ts");

/// The deployment message of everything a pull deploys. `deploy_push` commits no deploy that
/// carries it: the repository is where it came from.
const PULL_DEPLOY_MESSAGE: &str = "Pulled from git by automatic pull";

/// The job argument naming the repository and commit a pull was started for, and the synced
/// heads to go back to if it fails. The pull script does not read it.
const AUTO_PULL_MARKER: &str = "__git_sync_auto_pull";

/// How long a commit whose pull failed is left alone. A commit pushed meanwhile is pulled at
/// once: only the head that failed waits.
const RETRY_FAILED_HEAD_AFTER_S: i64 = 600;

const MAX_ERROR_LEN: usize = 500;

/// Per `workspace|repository`: the last pull job whose outcome was read, so a finished job is
/// looked up once. Lost on restart, which costs one more lookup.
static SETTLED_JOBS: LazyLock<Mutex<HashMap<String, Uuid>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Per `workspace|repository`: the head whose pull job last failed, and when. Lost on restart,
/// after which the failed job is read again and its head waits anew.
static FAILED_HEADS: LazyLock<Mutex<HashMap<String, (String, i64)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn to_jsonb<T: serde::Serialize>(value: &T) -> Result<serde_json::Value> {
    serde_json::to_value(value).map_err(|e| Error::internal_err(e.to_string()))
}

fn truncate_error(mut error: String) -> String {
    if error.len() > MAX_ERROR_LEN {
        let mut end = MAX_ERROR_LEN;
        while !error.is_char_boundary(end) {
            end -= 1;
        }
        error.truncate(end);
        error.push('…');
    }
    error
}

/// Writes one repository's synced heads and last pull status, leaving the rest of
/// `workspace_settings.git_sync` as a concurrent settings save wrote it. `keep_job_id` carries
/// the job of the status it replaces over, so that job's outcome is still read back.
async fn write_auto_pull_state(
    db: &DB,
    w_id: &str,
    repo_path: &str,
    synced: &HashMap<String, String>,
    status: &AutoPullStatus,
    keep_job_id: bool,
) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE workspace_settings
        SET git_sync = jsonb_set(
            git_sync,
            '{repositories}',
            (SELECT jsonb_agg(
                CASE WHEN elem->>'git_repo_resource_path' = $2 AND elem ? 'auto_pull'
                    THEN jsonb_set(
                        jsonb_set(elem, '{auto_pull,last_synced_sha}', $3, true),
                        '{auto_pull,last_pull_status}',
                        CASE WHEN $5 AND (elem->'auto_pull'->'last_pull_status') ? 'job_id'
                            THEN $4 || jsonb_build_object(
                                'job_id', elem->'auto_pull'->'last_pull_status'->'job_id')
                            ELSE $4 END,
                        true)
                    ELSE elem END)
             FROM jsonb_array_elements(git_sync->'repositories') AS elem)
        )
        WHERE workspace_id = $1
          AND jsonb_typeof(git_sync->'repositories') = 'array'
          AND jsonb_array_length(git_sync->'repositories') > 0
        "#,
    )
    .bind(w_id)
    .bind(repo_path)
    .bind(to_jsonb(synced)?)
    .bind(to_jsonb(status)?)
    .bind(keep_job_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Records a failed pull, or a head that could not be read, on the repository's status and
/// puts its synced heads back to `prev_synced`, so the commit is offered again.
///
/// The poller calls this while a pull may be running (the head could not be read meanwhile):
/// the status keeps that pull's job, or its outcome would never be read and a failed pull
/// would pass for synced.
pub async fn record_auto_pull_failure(
    db: &DB,
    w_id: &str,
    repo_path: &str,
    prev_synced: &HashMap<String, String>,
    error: String,
) {
    let status = AutoPullStatus {
        synced_sha: None,
        at: unix_now(),
        job_id: None,
        success: false,
        error: Some(truncate_error(error)),
    };
    if let Err(e) = write_auto_pull_state(db, w_id, repo_path, prev_synced, &status, true).await {
        tracing::error!(
            "git auto-pull: could not record the failure for {w_id}/{repo_path}: {e:#}"
        );
    }
}

enum PullOutcome {
    Running,
    /// With the commit and branch the script reports having applied, when it reports them,
    /// and when the job ended (unix seconds).
    Succeeded {
        sha: Option<String>,
        branch: Option<String>,
        at: i64,
    },
    Failed {
        head_sha: Option<String>,
        prev_synced: HashMap<String, String>,
        error: String,
    },
    /// Neither queued nor completed: deleted with the job history. Nothing to read back.
    Gone,
}

async fn pull_outcome(db: &DB, job_id: Uuid) -> Result<PullOutcome> {
    let completed: Option<(String, Option<String>, Option<String>, Option<String>, i64)> =
        sqlx::query_as(
            "SELECT status::text, result->>'sha', result->>'branch', result->'error'->>'message',
                    EXTRACT(EPOCH FROM completed_at)::bigint
             FROM v2_job_completed WHERE id = $1",
        )
        .bind(job_id)
        .fetch_optional(db)
        .await?;
    let Some((status, sha, branch, error, at)) = completed else {
        let queued: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM v2_job_queue WHERE id = $1)")
                .bind(job_id)
                .fetch_one(db)
                .await?;
        return Ok(if queued {
            PullOutcome::Running
        } else {
            PullOutcome::Gone
        });
    };
    if status == "success" {
        return Ok(PullOutcome::Succeeded { sha, branch, at });
    }
    let marker = sqlx::query_scalar::<_, Option<serde_json::Value>>(
        "SELECT args->$2 FROM v2_job WHERE id = $1",
    )
    .bind(job_id)
    .bind(AUTO_PULL_MARKER)
    .fetch_optional(db)
    .await?
    .flatten();
    let head_sha = marker
        .as_ref()
        .and_then(|m| m.get("head_sha"))
        .and_then(|s| s.as_str())
        .map(str::to_string);
    let prev_synced = marker
        .and_then(|mut m| m.get_mut("prev_synced").map(serde_json::Value::take))
        .and_then(|p| serde_json::from_value(p).ok())
        .unwrap_or_default();
    Ok(PullOutcome::Failed {
        head_sha,
        prev_synced,
        error: format!(
            "pull job {job_id} ended as {status}{}",
            error.map(|e| format!(": {e}")).unwrap_or_default()
        ),
    })
}

/// The username of `email` in `w_id` if it may still run a sync job: an admin of the workspace
/// whose account is disabled neither there nor on the instance.
async fn active_admin_username(db: &DB, w_id: &str, email: &str) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT u.username FROM usr u JOIN password p ON p.email = u.email
         WHERE u.workspace_id = $1 AND u.email = $2 AND u.is_admin AND NOT u.disabled
           AND NOT p.disabled",
    )
    .bind(w_id)
    .bind(email)
    .fetch_optional(db)
    .await?)
}

fn raw(value: serde_json::Value) -> Result<Box<RawValue>> {
    serde_json::value::to_raw_value(&value).map_err(|e| Error::internal_err(e.to_string()))
}

/// The arguments both directions of the job take. `origin` names this workspace in the
/// commits a push makes, which is how a pull recognises them. It is built on the instance's
/// uid, which servers and workers read alike: the base URL is not set on every one of them.
async fn job_args(db: &DB, w_id: &str, repo_path: &str) -> Result<HashMap<String, Box<RawValue>>> {
    let origin = format!("{}/{w_id}", get_instance_uid(db).await?);
    Ok(HashMap::from([
        ("workspace_id".to_string(), raw(w_id.into())?),
        (
            "repo_url_resource_path".to_string(),
            raw(repo_path.strip_prefix("$res:").unwrap_or(repo_path).into())?,
        ),
        // The CLI of this server's release, as the raw-app bundler asks npm for it.
        (
            "cli_command".to_string(),
            raw(serde_json::json!([
                "bun",
                "x",
                "--bun",
                format!(
                    "windmill-cli@{}.{}.{}",
                    GIT_SEM_VERSION.major, GIT_SEM_VERSION.minor, GIT_SEM_VERSION.patch
                )
            ]))?,
        ),
        ("origin".to_string(), raw(origin.into())?),
    ]))
}

/// Queues the job as `username`, under `job_path` in the runs list.
async fn enqueue_job(
    db: &DB,
    w_id: &str,
    username: &str,
    email: &str,
    job_path: &str,
    args: &HashMap<String, Box<RawValue>>,
) -> Result<Uuid> {
    let permissioned_as = username_to_permissioned_as(username);
    let authed = fetch_authed_from_permissioned_as(&permissioned_as, email, w_id, db).await?;
    let (job_id, tx) = push(
        db,
        PushIsolationLevel::IsolatedRoot(db.clone()),
        w_id,
        JobPayload::Code(RawCode {
            content: JOB_SCRIPT.to_string(),
            path: Some(job_path.to_string()),
            language: ScriptLang::Bun,
            ..Default::default()
        }),
        PushArgs { args, extra: None },
        username,
        email,
        permissioned_as,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        false,
        false,
        None,
        true,
        None,
        None,
        None,
        None,
        Some(&authed),
        false,
        None,
        None,
        None,
        None,
    )
    .await?;
    tx.commit().await?;
    Ok(job_id)
}

async fn enqueue_pull(
    db: &DB,
    w_id: &str,
    repo_path: &str,
    username: &str,
    email: &str,
    git_ref: &str,
    head_sha: &str,
    prev_synced: &HashMap<String, String>,
) -> Result<Uuid> {
    let mut args = job_args(db, w_id, repo_path).await?;
    args.insert(
        "pull_args".to_string(),
        // Without a commit to start from the job compares the whole repository: a first pull.
        raw(serde_json::json!({
            "since_sha": prev_synced.get(git_ref),
            "message": PULL_DEPLOY_MESSAGE,
        }))?,
    );
    args.insert(
        AUTO_PULL_MARKER.to_string(),
        raw(serde_json::json!({
            "repo_resource_path": repo_path,
            "branch": git_ref,
            "head_sha": head_sha,
            "prev_synced": prev_synced,
        }))?,
    );
    enqueue_job(db, w_id, username, email, "git sync pull", &args).await
}

/// Called with the head the poller just read for `repo`'s tracked branch. Reads back the last
/// pull's outcome if it is not known yet, then starts a pull when the head is not the synced
/// one. Returns the job started, if any.
///
/// The synced head moves when the job is queued, not when it ends, so a poll during the pull
/// starts no second one; a failed pull moves it back. A refusal to pull (no admin to run it as)
/// lands on the repository's status, not in the error.
pub async fn reconcile_and_enqueue_pull(
    db: &DB,
    w_id: &str,
    repo: &GitRepositorySettings,
    git_ref: &str,
    head_sha: &str,
    // Set by Enterprise's webhook receiver, which this build does not have.
    _delivery: Option<()>,
) -> Result<Option<Uuid>> {
    let Some(auto_pull) = repo.auto_pull.as_ref().filter(|a| a.enabled) else {
        return Ok(None);
    };
    let repo_path = repo.git_repo_resource_path.as_str();
    let key = format!("{w_id}|{repo_path}");
    let mut synced = auto_pull.last_synced_sha.clone();
    let last_job = auto_pull.last_pull_status.as_ref().and_then(|s| s.job_id);
    let mut last_failed = auto_pull
        .last_pull_status
        .as_ref()
        .is_some_and(|s| !s.success);

    let unread_job = last_job.filter(|id| SETTLED_JOBS.lock().unwrap().get(&key) != Some(id));
    if let Some(job_id) = unread_job {
        match pull_outcome(db, job_id).await? {
            PullOutcome::Running => return Ok(None),
            PullOutcome::Succeeded { sha, branch, at } => {
                // The branch may have moved between the poll and the clone: the script's
                // commit is the one the workspace reflects.
                let pulled = match (sha, branch) {
                    (Some(sha), Some(branch)) => {
                        synced.insert(branch, sha.clone());
                        Some(sha)
                    }
                    _ => synced.get(git_ref).cloned(),
                };
                let status = AutoPullStatus {
                    synced_sha: pulled,
                    at,
                    job_id: Some(job_id),
                    success: true,
                    error: None,
                };
                write_auto_pull_state(db, w_id, repo_path, &synced, &status, false).await?;
                last_failed = false;
            }
            PullOutcome::Gone => {}
            PullOutcome::Failed { head_sha: failed, prev_synced, error } => {
                record_auto_pull_failure(db, w_id, repo_path, &prev_synced, error).await;
                if let Some(failed) = failed {
                    FAILED_HEADS
                        .lock()
                        .unwrap()
                        .insert(key.clone(), (failed, unix_now()));
                }
                synced = prev_synced;
            }
        }
        SETTLED_JOBS.lock().unwrap().insert(key.clone(), job_id);
    }

    let now = unix_now();
    if synced.get(git_ref).map(String::as_str) == Some(head_sha) {
        // The head could not be read on an earlier poll, and can again.
        if last_failed {
            let status = AutoPullStatus {
                synced_sha: Some(head_sha.to_string()),
                at: now,
                job_id: last_job,
                success: true,
                error: None,
            };
            write_auto_pull_state(db, w_id, repo_path, &synced, &status, false).await?;
        }
        return Ok(None);
    }
    let waits = FAILED_HEADS
        .lock()
        .unwrap()
        .get(&key)
        .is_some_and(|(sha, at)| sha == head_sha && now - at < RETRY_FAILED_HEAD_AFTER_S);
    if waits {
        return Ok(None);
    }

    let started = match auto_pull.enabled_by.as_deref() {
        None => Err(
            "no admin is recorded to run automatic pull as: an admin must save the git sync \
             settings again"
                .to_string(),
        ),
        Some(email) => match active_admin_username(db, w_id, email).await? {
            None => Err(format!(
                "automatic pull runs as {email}, who is not an active admin of this workspace: \
                 an admin must save the git sync settings again"
            )),
            Some(username) => enqueue_pull(
                db, w_id, repo_path, &username, email, git_ref, head_sha, &synced,
            )
            .await
            .map_err(|e| format!("could not start the pull job: {e}")),
        },
    };
    let job_id = match started {
        Ok(job_id) => job_id,
        // Tried again on the next poll: no job ran, and a save by an admin fixes it at once.
        Err(error) => {
            record_auto_pull_failure(db, w_id, repo_path, &synced, error).await;
            return Ok(None);
        }
    };
    synced.insert(git_ref.to_string(), head_sha.to_string());
    // No synced commit until the job's outcome is read: the pull has only started.
    let status = AutoPullStatus {
        synced_sha: None,
        at: now,
        job_id: Some(job_id),
        success: true,
        error: None,
    };
    write_auto_pull_state(db, w_id, repo_path, &synced, &status, false).await?;
    tracing::info!(
        "git auto-pull: {w_id}/{repo_path} pulls {head_sha} of {git_ref} in job {job_id}"
    );
    Ok(Some(job_id))
}

/// The pull request checks this sweeps exist only on Enterprise builds.
pub async fn sweep_ci_test_checks(_db: &DB) {}
