# Local patches against upstream Windmill

This branch, `feature/custom-unlimited`, is Windmill's open-source code with a few patches:

- no Community Edition quotas on users, SSO users, groups and workspaces;
- SSO sign-in (Microsoft and the other providers of Instance settings → SSO), which the
  open-source code leaves as a stub;
- user creation and password changes, also stubs;
- workspace auto-add and auto-invite of instance accounts, also a stub;
- git sync without the cap of 2 workspace members, and both of its directions, which the
  open-source code leaves out: each deploy in the workspace is committed to the repository, and
  new commits of the tracked branch are added and updated in the workspace (nothing is deleted
  there);
- Cargo's version where the build cannot describe a release tag, so version-gated features stay
  on;
- AI Portal branding: its mark as the favicon and app icons, on the loading screen, sidebar,
  sign-in pages and loading indicators, "AI Portal" as the name there and in page titles, and no
  "Powered by Windmill" badge on shared apps.

It is built from Community Edition code only, with the cargo features
`oss_core,all_languages,jemalloc` (never `private`, `enterprise`, `no_auth` or `oss`), and uses no
Enterprise license. Remotes: `origin` is this fork (`https://github.com/executivecentre/windmill`),
`upstream` is Windmill (`https://github.com/windmill-labs/windmill`, read-only).

## Baseline

Upstream commit `a72484b2aaeccbd5a2d19e71ee75d21494ea74f4` (`chore(main): release 1.849.0`).

## Building and testing

- Image: upstream's `Dockerfile` with `--build-arg features=oss_core,all_languages,jemalloc`.
- From `backend/`, with `DATABASE_URL` naming a Postgres in which the tests may create databases:
  `cargo test -p windmill-api-integration-tests --test oss_sso_login --test oss_user_management
  --test oss_auto_invite --test users --test login_link --test workspaces`, and
  `cargo test --test oss_git_auto_pull`.
- From `frontend/`: `npm run check` and `npx vitest run src/lib/components/sessions/`.

## Upgrading to a newer upstream release

1. `git fetch upstream --tags`, then rebase a copy of the branch:
   `git switch -c upgrade/<tag> feature/custom-unlimited && git rebase --onto <tag> <baseline>`.
   A conflict means upstream changed a patched spot: the file's **Re-apply** note says what to keep.
2. Run `local/scripts/check-upstream.sh <tag>` ([Checking the patch set](#checking-the-patch-set)),
   then the tests, and update the baseline above.
3. Tag the commit being replaced, which deployments' submodule pointers name and a force push would
   orphan: `git tag deployed/<old-version> feature/custom-unlimited`, and push the tag. Then move
   the branch to `upgrade/<tag>` and `git push --force-with-lease origin feature/custom-unlimited`.

Windmill's migrations only move forward: back up the database before a new release first runs.

## Modified upstream files

### `.gitignore`

- **Change**: `!/local/` right after upstream's `local/` rule.
- **Reason**: upstream ignores every directory named `local`; this fork keeps its notes and checks
  in the root `local/`.
- **Re-apply**: keep `!/local/` right after whatever rule matches the root `local/`.

### `backend/windmill-common/src/utils.rs`

- **Change**: the `git_version!` call that defines `GIT_VERSION` drops `--always` and takes
  `cargo_prefix = "v"`, so a build in which `git describe` finds no tag, or cannot run, reports
  `v<Cargo version>`, not a bare commit hash or `unknown-version`.
- **Reason**: this fork has no tags, and the image is built from it as a submodule of the
  deployment repository, whose `.git` file names a directory outside the build context, so
  `git describe` fails there. A bare hash or `unknown-version` parses as 0.1.0, which
  `min_version.rs` takes for the oldest worker: every version-gated feature turns off (token
  hashes, AES-GCM secrets, ...), and the raw-app bundler asks npm for `windmill-cli@0.1.0`.
- **Re-apply**: keep `cargo_prefix = "v"`, and no `--always`, on whatever defines `GIT_VERSION`,
  and check that `windmill --version` in a built image prints the release.

### `backend/windmill-api-groups/src/groups.rs`

- **Change**: `_check_nb_of_groups` returns `Ok(())`.
- **Reason**: removes the cap of 3 groups. Its call site, reserved names and conflict checks stay.
- **Re-apply**: keep the signature, with `Ok(())` as the body.

### `backend/windmill-api-workspaces/src/workspaces.rs`

- **Change**: `_check_nb_of_workspaces` and `_check_nb_of_archived_workspaces` return `Ok(())`.
- **Reason**: removes the caps of 2 workspaces besides `admins` and 1 archived workspace.
  `CREATE_WORKSPACE_REQUIRE_SUPERADMIN` (on unless set to something other than `true`) still
  decides who may create workspaces.
- **Re-apply**: as for groups, per function.
- **Change**: `CE_GIT_SYNC_MAX_USERS` is `i64::MAX` instead of `2`.
- **Reason**: removes the cap of 2 workspace members on git sync (`check_git_sync_access`,
  `get_git_sync_enabled`). The cap of one repository per workspace stays.
- **Re-apply**: the same value; if upstream moves the cap, neutralise its comparison only.
- **Change**: `edit_git_sync_config` and `edit_git_sync_repository` refuse automatic pull only in
  webhook mode (`auto_pull_needs_webhook`, `AUTO_PULL_WEBHOOK_ONLY_ERROR`) instead of whenever it
  is enabled.
- **Reason**: upstream refuses it because its Community build has no poller. This build has one
  (`backend/src/monitor.rs`) but no webhook receiver, so only a webhook-only repository would
  never pull.
- **Re-apply**: narrow both refusals again. The stripping and carrying over of server-owned
  state around them (`sanitize_client_auto_pull`, `last_synced_sha`, `last_pull_status`) is
  upstream's and `git_sync_oss_local.rs` relies on it.

### `backend/windmill-git-sync/src/git_sync_oss.rs`

- **Change**: declares `git_sync_oss_local.rs` as `pub mod local`. The deploy hooks
  `handle_deployment_metadata` and `handle_deployment_metadata_batch`, which do nothing upstream,
  call `local::deploy_push::push_deployed` and still always return `Ok`.
- **Reason**: the open-source build has neither automatic pull nor the commit of a deploy to the
  repository.
- **Re-apply**: re-add the declaration and the two calls. If a hook gains or loses a parameter,
  pass `push_deployed` who deployed, what and with which message.

### `backend/windmill-git-sync/src/lib.rs`

- **Change**: without `private`, re-exports `reconcile_and_enqueue_pull`,
  `record_auto_pull_failure` and `sweep_ci_test_checks` from `git_sync_oss::local`.
- **Reason**: the names the poller calls, which upstream exports from Enterprise code only.
- **Re-apply**: re-add the `pub use`. If the poller calls another function of
  `windmill_git_sync`, or one of these with other arguments, change `git_sync_oss_local.rs`.

### `backend/src/monitor.rs`

- **Change**: the automatic pull poller is no longer gated on `private`: its call in
  `git_auto_pull_f`, `GIT_AUTO_PULL_LOCK_ID`, `poll_git_auto_pull`, `AUTO_PULL_LAST_POLL`,
  `AUTO_PULL_POLL_SLACK_S` and `poll_git_auto_pull_inner`. The fork branch sync inside it
  (`poll_git_fork_branches` and its call) is, as workspace forks are Enterprise only.
- **Reason**: the poller is open-source code that only its gates keep out of this build. It reads
  each tracked branch's head about every minute and hands it to `git_sync_oss_local.rs`.
- **Re-apply**: remove `#[cfg(feature = "private")]` from those six items and put it on the
  `if auto_pull.sync_forks` statement. The poller's `sqlx::query!` needs its entry in
  `backend/.sqlx`, which upstream commits; a compile tells.

### `frontend/src/lib/components/git_sync/GitSyncRepositoryCard.svelte`

- **Change**: the "Automatically deploy changes from Git" toggle is neither disabled without a
  license nor badged Enterprise.
- **Reason**: the UI's lock on automatic pull.
- **Re-apply**: remove `disabled={!$enterpriseLicense}` and the `EEOnly` snippet from that toggle
  only: the toggles next to it stay locked.

### `frontend/src/lib/components/git_sync/setup/ConfigureSyncStep.svelte`

- **Change**: as for `GitSyncRepositoryCard.svelte`, on the setup wizard's "Automatically deploy
  changes from Git" toggle.
- **Reason**: as for `GitSyncRepositoryCard.svelte`.
- **Re-apply**: as for `GitSyncRepositoryCard.svelte`.

### `frontend/src/lib/components/git_sync/GitSyncContext.svelte.ts`

- **Change**: a new connection starts with `auto_pull.enabled` `false` instead of `true`.
- **Reason**: upstream's Community server refuses that default on save; this one would accept it
  and start deploying from Git without an admin having chosen to.
- **Re-apply**: set the default to `false` again wherever a new connection is built.

### `frontend/src/lib/components/git_sync/GitSyncSection.svelte`

- **Change**: the "CE Limited Feature" notice no longer says git sync needs a workspace of at most
  `max_users` members. "See sync jobs" lists the preview jobs at the paths `git sync pull` and
  `git sync push` instead of the deployment callbacks.
- **Reason**: the cap is gone, and `max_users` would print as `i64::MAX`. This build's sync jobs
  are not deployment callbacks (see `git_sync_oss_local.rs`), so upstream's link lists nothing.
- **Re-apply**: drop the sentence again; keep the rest of the notice. Point the link at the two
  job paths again.

### `frontend/src/lib/components/sessions/sessionState.svelte.ts`

- **Change**: `CE_MAX_NON_ADMIN_WORKSPACES` is `Number.POSITIVE_INFINITY` instead of `2`.
- **Reason**: the UI's copy of the workspace cap.
- **Re-apply**: the same value; if upstream moves the cap, neutralise its comparison only.

### `frontend/src/lib/components/sessions/WorkspaceFamilyPicker.svelte`

- **Change**: `CE_MAX_NON_ADMIN_WORKSPACES` is `Number.POSITIVE_INFINITY` instead of `2`, so the
  "Workspace limit reached" row never shows.
- **Reason**: the UI's copy of the workspace cap.
- **Re-apply**: as for `sessionState.svelte.ts`.

### `frontend/src/lib/components/sessions/forkStaging.svelte.ts`

- **Change**: `CE_MAX_NON_ADMIN_WORKSPACES` is `Number.POSITIVE_INFINITY` instead of `2`, so a
  Home draft can stage a new fork whatever the number of workspaces.
- **Reason**: the UI's copy of the workspace cap.
- **Re-apply**: as for `sessionState.svelte.ts`.

### `frontend/src/lib/components/sessions/sessionState.test.ts`

- **Change**: the test that expected the cap to refuse a fork now expects the fork to be created.
- **Reason**: pins the removal of the cap.
- **Re-apply**: keep upstream's setup and assert that `createWorkspaceFork` is called.

### `frontend/src/lib/components/AuthSettings.svelte`

- **Change**: the SSO tab's "Limited to 10 SSO users" notice is removed.
- **Reason**: this build has no such limit. The rest of the tab is upstream's, and configures the
  sign-in of `oauth2_oss_local.rs`.
- **Re-apply**: remove the notice again.

### `frontend/static/logo.svg`

- **Change**: the brand mark (`BRAND_MARK_PATH` of `src/lib/branding.ts`) in `BRAND_COLOR`, white
  under a dark colour scheme, instead of Windmill's.
- **Reason**: the favicon (`app.html`, `favicon.ts`). It is also the manifest's SVG icon and the
  default source of a new low-code image component. A static file cannot import `branding.ts`,
  so this copy changes with it.
- **Re-apply**: overwrite upstream's file with this one.

### `frontend/src/lib/favicon.ts`

- **Change**: the status favicon of a run page draws the brand mark (`LOGO_MARK`, built from
  `branding.ts` and scaled to the 256-unit canvas, white under a dark colour scheme) instead of
  Windmill's polygons.
- **Reason**: otherwise a run page swaps the favicon back to Windmill's mark.
- **Re-apply**: replace whatever inlines Windmill's logo with `LOGO_MARK`.

### `frontend/src/routes/(root)/(logged)/+layout.svelte`

- **Change**: the sidebar's brand row (the Home link) shows `BrandIcon` and `BRAND_NAME` instead
  of `WindmillIcon` and "Windmill" (a whitelabel license name still takes precedence), and
  `apple-mobile-web-app-title` is `BRAND_NAME`.
- **Reason**: the console's brand.
- **Re-apply**: on whatever renders the sidebar brand, swap the icon and the fallback name; set
  the meta tag again.

### `frontend/src/routes/+layout.svelte`

- **Change**: the default page title ends in `BRAND_NAME` instead of "Windmill".
- **Reason**: the browser tab's title on most pages.
- **Re-apply**: replace "Windmill" in the `<title>` template.

### `frontend/src/routes/(root)/(logged)/pipeline/+page.svelte`

- **Change**: the `<title>` ends in `BRAND_NAME` instead of "Windmill".
- **Reason**: this page sets its own tab title.
- **Re-apply**: as for the root layout.

### `frontend/src/routes/(root)/(logged)/pipeline/[folder]/+page.svelte`

- **Change**: the `<title>` ends in `BRAND_NAME` instead of "Windmill".
- **Reason**: this page sets its own tab title.
- **Re-apply**: as for the root layout.

### `frontend/src/routes/(styled)/public_run/[workspace]/[id]/+page.svelte`

- **Change**: the `<title>` ends in `BRAND_NAME` instead of "Windmill".
- **Reason**: this page sets its own tab title.
- **Re-apply**: as for the root layout.

### `frontend/src/routes/(root)/(logged)/user/(user)/login/+page.svelte`

- **Change**: the login page's centred mark is `BrandIcon`, spinning slowly, instead of
  `WindmillIcon`. A whitelabel license name still hides it.
- **Reason**: the login page's brand.
- **Re-apply**: swap the icon above the login heading.

### `frontend/src/lib/components/LoginHeading.svelte`

- **Change**: the instance name falls back to `BRAND_NAME` instead of "Windmill", so the heading
  reads "Log in to AI Portal" ("Log in or sign up to AI Portal" with third-party sign-in).
- **Reason**: the login page's brand.
- **Re-apply**: change the fallback name again.

### `frontend/src/app.html`

- **Change**: the loading screen shown before the app starts (and so before SSO sign-in) shows
  `/logo.svg` turning as slowly as the login page's mark (50 s a turn, none under reduced
  motion) instead of Windmill's inline polygons and their `.st2`/`.st3` styles.
- **Reason**: the first thing every page load paints.
- **Re-apply**: replace the SVG inside `#svelte-global-loader` with the `<img>` again, and its
  styles with `#wm-splash-mark`'s.
- **Change**: the public app script (`/public/…`, `/a/…`) also sets the `dark` class on `<html>`
  where it paints the dark body background.
- **Reason**: only `PublicApp.svelte` sets that class, and the sign-in, no-access and not-found
  cards of `PublicAppFrame.svelte` render without it: light-theme text and cards on the dark
  background.
- **Re-apply**: toggle the class next to `data-wm-public-app`. Drop it once upstream sets the
  class for those cards itself.

### `frontend/static/manifest.webmanifest`

- **Change**: `name` and `short_name` are "AI Portal" (`BRAND_NAME`) instead of "Windmill".
- **Reason**: the installed app's name.
- **Re-apply**: set both names again.

### `frontend/static/apple-touch-icon.png`

- **Change**: the brand mark in `BRAND_COLOR` on white, 180×180, instead of Windmill's.
- **Reason**: the home-screen icon on iOS (`app.html`).
- **Re-apply**: overwrite upstream's file with this one. To redraw it, render `static/logo.svg`
  at the size with any SVG rasteriser: the mark spans 72% of the square here, 90% in `pwa-192.png`
  and `pwa-512.png` (transparent), 60% in `pwa-maskable-512.png` (white, inside the safe zone).

### `frontend/static/pwa-192.png`

- **Change**: the brand mark, as for `apple-touch-icon.png`.
- **Reason**: the installed app's icon (`manifest.webmanifest`).
- **Re-apply**: as for `apple-touch-icon.png`.

### `frontend/static/pwa-512.png`

- **Change**: the brand mark, as for `apple-touch-icon.png`.
- **Reason**: the installed app's icon (`manifest.webmanifest`).
- **Re-apply**: as for `apple-touch-icon.png`.

### `frontend/static/pwa-maskable-512.png`

- **Change**: the brand mark, as for `apple-touch-icon.png`.
- **Reason**: the installed app's icon where the platform masks it to a shape.
- **Re-apply**: as for `apple-touch-icon.png`.

### `frontend/src/lib/components/LoginPageHeader.svelte`

- **Change**: the header's brand is `BrandIcon` and `BRAND_NAME` instead of `WindmillIcon` and
  "Windmill" (a whitelabel license name still takes precedence).
- **Reason**: the header of every `CenteredModal` page: the SSO callback, logout, first sign-in,
  workspace list, invitations, password reset.
- **Re-apply**: swap the icon and the fallback name.

### `frontend/src/lib/components/CenteredModal.svelte`

- **Change**: `title` defaults to `BRAND_NAME` instead of "Windmill".
- **Reason**: the heading of the pages that pass no title.
- **Re-apply**: change the default again.

### `frontend/src/lib/components/ScriptEditor.svelte`

- **Change**: the turning mark on the test run's Cancel button is `BrandIcon` instead of
  `WindmillIcon`.
- **Reason**: a loading indicator showing the brand. Windmill's mark stays where it means Windmill
  itself (the Hub toggles, the integration icons).
- **Re-apply**: swap the icon; keep its props.

### `frontend/src/lib/components/Dev.svelte`

- **Change**: as for `ScriptEditor.svelte`, on its Cancel button.
- **Reason**: as for `ScriptEditor.svelte`.
- **Re-apply**: as for `ScriptEditor.svelte`.

### `frontend/src/lib/components/dbt/DbtEditor.svelte`

- **Change**: as for `ScriptEditor.svelte`, on its Cancel button.
- **Reason**: as for `ScriptEditor.svelte`.
- **Re-apply**: as for `ScriptEditor.svelte`.

### `frontend/src/lib/components/flows/FlowEditor.svelte`

- **Change**: as for `ScriptEditor.svelte`, on the flow's loading screen.
- **Reason**: as for `ScriptEditor.svelte`.
- **Re-apply**: as for `ScriptEditor.svelte`.

### `frontend/src/routes/(root)/(logged)/user/(user)/workspaces/+page.svelte`

- **Change**: as for `ScriptEditor.svelte`, next to the heading while the list loads.
- **Reason**: as for `ScriptEditor.svelte`.
- **Re-apply**: as for `ScriptEditor.svelte`.

### `frontend/src/routes/(root)/(logged)/workspace_settings/checkout/+page.svelte`

- **Change**: as for `ScriptEditor.svelte`, on the waiting screen.
- **Reason**: as for `ScriptEditor.svelte`.
- **Re-apply**: as for `ScriptEditor.svelte`.

### `frontend/src/routes/(styled)/oauth/callback_slack/+page.svelte`

- **Change**: as for `ScriptEditor.svelte`, on the waiting screen.
- **Reason**: as for `ScriptEditor.svelte`.
- **Re-apply**: as for `ScriptEditor.svelte`.

### `frontend/src/routes/(styled)/oauth/callback_slack/instance/+page.svelte`

- **Change**: as for `ScriptEditor.svelte`, on the waiting screen.
- **Reason**: as for `ScriptEditor.svelte`.
- **Re-apply**: as for `ScriptEditor.svelte`.

### `frontend/src/routes/(styled)/shared_sessions/[workspace]/[id]/+page.svelte`

- **Change**: the header's mark is `BrandIcon` instead of `WindmillIcon`.
- **Reason**: a shared session's public page.
- **Re-apply**: swap the header icon.

### `frontend/src/lib/components/apps/editor/PublicApp.svelte`

- **Change**: the "Powered by Windmill" badge at the bottom right of shared apps (public, custom
  path and embed routes) is removed, with the imports only it used and its mention in the props'
  comments.
- **Reason**: shared apps carry no Windmill attribution.
- **Re-apply**: remove the badge again; `license` stays, it still gates a low-code app's custom
  CSS.

### `frontend/src/lib/components/apps/editor/publicAppApi.ts`

- **Change**: `getLicenseOrUndefined`'s comment no longer mentions the badge.
- **Reason**: follows the badge's removal.
- **Re-apply**: drop the badge from the comment.

### `backend/windmill-api/src/oauth2_oss.rs`

- **Change**: `build_oauth_clients` fills `logins` from `oauth2_oss_local.rs` instead of leaving it
  empty; `global_service` serves that file's routes (`/list_logins`, `/login/{client}`,
  `/login_callback/{client}`) instead of the empty `list_logins` stub, which stays with
  `#[allow(dead_code)]`; `check_nb_of_user` (10 SSO accounts, 50 accounts) returns `Ok(())`.
- **Reason**: the open-source build has no SSO sign-in; the official images get it, and those
  caps, from Enterprise code.
- **Re-apply**: re-add the `mod local` declaration and the two calls, and keep `check_nb_of_user`
  a no-op. If upstream ever ships open-source SSO sign-in, use it and drop `oauth2_oss_local.rs`.

### `backend/windmill-api/src/users_oss.rs`

- **Change**: the stubs `create_user`, `set_password` and `hash_password`, which returned "not
  implemented", delegate to `users_oss_local.rs`, declared `pub(crate) mod local` so that SSO
  sign-in shares its account insertion.
- **Reason**: without them nobody can create a user or change a password, the default admin's
  `changeme` included.
- **Re-apply**: re-add the declaration and the three one-line delegations. If upstream changes a
  stub's signature, change the matching function in `users_oss_local.rs`.

### `backend/windmill-api-workspaces/src/workspaces_oss.rs`

- **Change**: the stub `edit_auto_invite`, which returned "Not implemented on OSS", delegates to
  `workspaces_oss_local.rs`, declared `pub mod local` so that account creation in `windmill-api`
  can call its `join_auto_invite_workspaces`.
- **Reason**: without it, Workspace settings → Users cannot switch on auto-add or auto-invite. The
  official images get both from Enterprise code.
- **Re-apply**: re-add the declaration and the one-line delegation. If upstream changes the stub's
  signature or `EditAutoInvite`, change `workspaces_oss_local.rs` to match.

### `backend/windmill-api-integration-tests/Cargo.toml`

- **Change**: depends on `windmill-api` with the `oauth2` feature.
- **Reason**: `tests/oss_sso_login.rs` loads SSO clients into the test server.
- **Re-apply**: re-add the dependency.

### `backend/Cargo.lock`

- **Change**: the `windmill-api` entry this adds to the dependencies of
  `windmill-api-integration-tests`.
- **Re-apply**: let cargo regenerate it.

## Files added outside `local/`

They sit next to upstream code because the build and test layout needs them there, and they
conflict with nothing on rebase. They do build upstream types, though: a field upstream adds to
one breaks the build, not the merge, and neither git nor `check-upstream.sh` notices it, only a
compile.

- `backend/windmill-api/src/oauth2_oss_local.rs`: SSO sign-in. Providers come from the `oauths`
  instance setting (Instance settings → SSO): one with a `login_config` (Microsoft with its tenant,
  Okta, Auth0, custom) uses it, the others `backend/oauth_login.json`, and Microsoft without a
  tenant is not offered, since its fallback `/common` admits any Microsoft account. The callback
  matches the account by lower-cased e-mail (`docs/auth-surface.md`): an account of the same
  provider signs in, a `pending_oauth` one is claimed, a new e-mail gets an account unless
  pre-existing users are required, superadmin, devops and disabled accounts are refused, and so
  are accounts of another login type unless pre-existing users are required. It sends no PKCE:
  the SSO tab's "Send PKCE" toggle, switched on for a new provider, has no effect in this build,
  and a provider that requires PKCE cannot sign users in.
- `backend/windmill-api/src/users_oss_local.rs`: user creation, password changes (Argon2id) and
  the account insertion SSO sign-in shares, which also joins each new account to the workspaces
  that auto-add or auto-invite it. Setting a password on a `pending_oauth` account makes it a
  password account, which upstream's `check_password_login_allowed` refuses for a member a
  `RequireSso` ruleset holds.
- `backend/windmill-api-workspaces/src/workspaces_oss_local.rs`: workspace auto-add and
  auto-invite. The setting is `workspace_settings.auto_invite` in the shape the frontend reads
  (`enabled`, `domain`, `operator`, `role`, `mode`), beside the Enterprise instance-group keys,
  which every write keeps. Switching it on applies it to the existing accounts: all of them for
  "anyone joining the instance" (`domain` `*`), else those of the admin's e-mail domain. Every
  account created afterwards, by an admin or by a first SSO sign-in, joins in the transaction that
  creates it, with `added_via` `{"source": "domain"}` (the UI's "Auto-add" badge). A workspace
  whose setting cannot be applied, such as one naming a deleted role, is skipped with a warning
  and never fails the account's creation. Auto-add needs instance-wide usernames (automated
  username creation, on by default), and sends no `UserAddedWorkspace` instance event, which a
  manual add sends. It leaves out a password account where a `RequireSso` ruleset holds it
  (upstream's `check_new_member_sso`, which every other way into a workspace calls).
- `backend/windmill-git-sync/src/git_sync_oss_local.rs`: automatic pull from git. Given a tracked
  branch's head by the poller, it runs the pull direction of `git_sync_oss_local_job.ts` as the
  admin who last saved the settings with automatic pull on (`enabled_by`), and refuses on the
  repository's status once that admin is no longer an active admin of the workspace. The synced
  head moves when the job is queued and moves back if the job fails, whose outcome is read on a
  later poll (nothing hooks into the worker); a head whose job failed is retried after 10
  minutes, or at once when a new commit arrives. Polling only, about every minute: no webhook,
  no fork branches, and no GitHub App repositories, which the poller skips. A private repository
  needs an HTTPS URL carrying a token; an SSH URL is refused. The server needs `git` and must
  reach the repository. Both sync jobs are preview jobs, at the paths `git sync pull` and
  `git sync push`, not deployment callbacks.
- `backend/windmill-git-sync/src/git_sync_oss_local_push.rs`: the commit of each deploy to the
  repository. Called by the deploy hooks of `git_sync_oss.rs`, it queues the push direction of
  `git_sync_oss_local_job.ts` for every repository whose type and path filters the deployed item
  passes. The job runs as an active admin of the workspace, so whoever deploys needs no access
  to the repository's credential: the admin who turned automatic pull on, else the user who
  deployed when an admin, else the admin of longest standing. A workspace without an active
  admin runs it as the user who deployed. The commit's author is the user who deployed. A deploy made by an automatic pull is
  not committed, recognised by its deployment message. Users, groups, workspace settings, the
  encryption key, workspace dependencies and data table migrations are not committed. Neither is
  a pull request opened for a promotion repository's branch.
- `backend/windmill-git-sync/src/git_sync_oss_local_job.ts`: both jobs, a Bun script the server
  sends as the job's code. It uses the CLI of the server's release (`bun x
  windmill-cli@<version>`, so workers need the npm registry), and refuses a repository without
  `wmill.yaml`, changing nothing.
  - Pull clones the tracked branch and runs `wmill sync push --yes --keep-deleted`: items are
    added and updated, and never deleted, so what exists only in the workspace stays, and an item
    deleted from the repository must be deleted in the workspace by hand. The first pull compares
    the whole repository, and overwrites a workspace item at the same path as one in it. Later
    pulls apply only the items that commits made elsewhere changed since the last pull, so an
    item deployed in the workspace and not committed yet is kept unless such a commit changed
    it too, in which case the repository's copy wins. Pull differs from the hub script "Pull
    from repo" runs on the settings page, which deletes what the repository lacks.
  - Push exports the deployed items with `wmill sync git-deploy`, the CLI's hidden step for
    this, then commits and pushes what changed, deletions and renames included. A push refused
    because the branch moved starts over from a new clone, up to 3 times, so the workspace's
    copy of the deployed items lands on top of whatever moved the branch. Its commits end with a
    `Windmill-Workspace: <instance uid>/<workspace>` trailer, which is how a pull knows the
    commits that are not from elsewhere. The uid is the `uid` global setting, not the base URL,
    which workers may not have; an instance restored from another's database shares its uid, so
    the two would take each other's commits for their own.
- `backend/tests/oss_git_auto_pull.rs`: automatic pull refuses a demoted or deactivated admin,
  and a deploy queues a push only when the repository syncs the item and no pull made it. It
  uses upstream's fixture `tests/fixtures/git_sync_autopull_identity.sql`.
- `frontend/src/lib/branding.ts`: the brand in one place, `BRAND_NAME`, `BRAND_COLOR` and the
  mark (`BRAND_MARK_PATH` in a `BRAND_MARK_SIZE` square). Every patched brand spot reads it;
  `static/logo.svg` repeats the mark and colour, `static/manifest.webmanifest` the name, and the
  static PNG icons are drawn from `logo.svg`. Rebranding means editing these and redrawing those.
- `frontend/src/lib/components/icons/BrandIcon.svelte`: the brand mark as an inline SVG, in
  `BRAND_COLOR` under the light theme and white under the dark one, whatever text colour the
  caller passes, or white throughout with `white` (the red Cancel buttons). It accepts
  `WindmillIcon`'s props, `spin` included (off under reduced motion).
- `backend/windmill-api-integration-tests/tests/oss_sso_login.rs`: SSO sign-in against a mock
  provider.
- `backend/windmill-api-integration-tests/tests/oss_user_management.rs`: user creation and
  password changes.
- `backend/windmill-api-integration-tests/tests/oss_auto_invite.rs`: auto-add and auto-invite,
  with the request bodies the frontend sends.

## Checking the patch set

`local/scripts/check-upstream.sh <upstream-ref>` compares the committed branch with
`<upstream-ref>`: the files outside `local/` that differ must be exactly the entries of the two
sections above, and a `git grep` for edition-limit wording (`without an enterprise license`,
`maximum number of`, `CE_MAX`, `check_nb_of`, `Community edition is limited`, `limited to <n>`)
must find exactly the hits recorded in `local/edition-limits.txt`. A new hit after an upgrade is
upstream code to review: a new cap to patch, or an unrelated string. Record the reviewed state with
`local/scripts/check-upstream.sh --print-limits > local/edition-limits.txt`.

Left unpatched on purpose: the cloud-only quotas (behind `CLOUD_HOSTED`), the 30-day cap on job
retention (`CE_MAX_RETENTION_PERIOD_SECS`), and the rule that only superadmins join the `admins`
workspace.
