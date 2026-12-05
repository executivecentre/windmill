#[cfg(feature = "private")]
#[allow(unused)]
pub use crate::git_sync_ee::*;

// Local patch (local/PATCHES.md): automatic pull from git, absent from this file upstream.
#[cfg(not(feature = "private"))]
#[path = "git_sync_oss_local.rs"]
pub mod local;

#[cfg(not(feature = "private"))]
use windmill_common::error::Result;

#[cfg(not(feature = "private"))]
use crate::{DeployedObject, DB};

#[cfg(not(feature = "private"))]
pub async fn handle_deployment_metadata<'c>(
    email: &str,
    created_by: &str,
    db: &DB,
    w_id: &str,
    obj: DeployedObject,
    deployment_message: Option<String>,
    _skip_db_insert: bool,
    _renamed_from: Option<&str>,
) -> Result<()> {
    // Local patch (local/PATCHES.md): upstream does nothing here.
    local::deploy_push::push_deployed(
        db,
        w_id,
        email,
        created_by,
        &[obj],
        deployment_message.as_deref(),
    )
    .await;
    return Ok(());
}

#[cfg(not(feature = "private"))]
pub async fn tally_deployed_object_changes(
    _w_id: &str,
    _obj: &DeployedObject,
    _db: &DB,
    _renamed_from: Option<&str>,
    _origin: Option<windmill_common::deploy_origin::DeployOrigin>,
) -> Result<()> {
    // Workspace forks are an enterprise feature and not part of the open-source version
    return Ok(());
}

#[cfg(not(feature = "private"))]
pub async fn handle_fork_branch_creation<'c>(
    _email: &str,
    _created_by: &str,
    _db: &DB,
    _w_id: &str,
    _fork_workspace_id: &str,
) -> Result<Vec<uuid::Uuid>> {
    return Ok(vec![]);
}

#[cfg(not(feature = "private"))]
pub async fn handle_deployment_metadata_batch<'c>(
    email: &str,
    created_by: &str,
    db: &DB,
    w_id: &str,
    objs: Vec<DeployedObject>,
    deployment_message: Option<String>,
) -> Result<()> {
    // Local patch (local/PATCHES.md): upstream does nothing here.
    local::deploy_push::push_deployed(
        db,
        w_id,
        email,
        created_by,
        &objs,
        deployment_message.as_deref(),
    )
    .await;
    return Ok(());
}
