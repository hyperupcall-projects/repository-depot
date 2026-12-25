//! Backend tasks for Import: previewing where repos would go, then moving them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use tokio::sync::mpsc;
use tokio::task::spawn_blocking;

use super::{Shared, lock, start_run, with_db};
use crate::git::import::{self, Discovery, ImportPreview, PlanContext};
use crate::jobs::{Run, RunSpec, Target, TargetStatus};
use crate::layout;

/// Moves one repo. `mv` renames when it can and copies across filesystems; `-n` refuses to
/// overwrite, and the check afterwards turns a refusal into a failure.
const MOVE_SCRIPT: &str = r#"set -e
mkdir -p -- "$(dirname -- "$REPOSITORY_DEPOT_DEST")"
mv -n -T -- "$REPOSITORY_DEPOT_SOURCE" "$REPOSITORY_DEPOT_DEST"
if [ -e "$REPOSITORY_DEPOT_SOURCE" ]; then
  echo "Not moved: something is already at $REPOSITORY_DEPOT_DEST" >&2
  exit 1
fi
echo "Moved $REPOSITORY_DEPOT_SOURCE to $REPOSITORY_DEPOT_DEST"
set +e
if [ -n "$(ls -A "$REPOSITORY_DEPOT_DEST/.git/worktrees" 2>/dev/null)" ]; then
  git -C "$REPOSITORY_DEPOT_DEST" worktree repair && echo "Repaired linked worktrees"
fi
if [ -n "$REPOSITORY_DEPOT_RENAME_ORIGIN" ]; then
  git -C "$REPOSITORY_DEPOT_DEST" remote rename origin "$REPOSITORY_DEPOT_RENAME_ORIGIN" \
    && echo "Renamed remote origin to $REPOSITORY_DEPOT_RENAME_ORIGIN"
fi
exit 0"#;

/// One planned move, as confirmed in the preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportMove {
    pub source: PathBuf,
    /// Relative to the clone root.
    pub destination: String,
    pub rename_origin: bool,
}

/// A clone and its expected path before accounting for clashes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutMove {
    pub source: PathBuf,
    pub expected: String,
    /// The GitHub owner to use on a clash, when `expected` is unqualified.
    pub owner: Option<String>,
}

fn clone_root(shared: &Shared) -> Result<PathBuf> {
    let root = lock(&shared.config)
        .clone_root
        .clone()
        .ok_or_else(|| anyhow!("Set a clone root in Settings first."))?;
    if !root.is_dir() {
        bail!("The clone root {} doesn't exist.", root.display());
    }
    Ok(root)
}

/// Searches `folder` (or takes `paths` as the repos) and plans each move.
pub(super) async fn preview(
    shared: &Shared,
    folder: Option<PathBuf>,
    paths: Vec<PathBuf>,
) -> Result<ImportPreview> {
    let root = clone_root(shared)?;
    let discovery = match &folder {
        Some(folder) => {
            let folder = folder.clone();
            spawn_blocking(move || import::discover(&folder)).await??
        }
        None => Discovery {
            repos: paths,
            ..Default::default()
        },
    };
    let (existing_paths, clones_by_repo) =
        with_db(shared, |db| Ok((db.clone_paths()?, db.clones_by_repo()?))).await?;
    let (default_remote, github_aliases) = {
        let config = lock(&shared.config);
        (
            config.remotes.default_name.clone(),
            config.github.ssh_host_aliases.clone(),
        )
    };
    let cx = PlanContext {
        root,
        default_remote,
        github_aliases,
        existing_paths,
        clones_by_repo,
    };
    Ok(import::plan(discovery, folder, &cx).await)
}

/// Moves repos into the layout through the job engine, then rescans.
pub(super) async fn run_import(
    shared: Arc<Shared>,
    moves: Vec<ImportMove>,
    scan_tx: mpsc::UnboundedSender<()>,
) -> Result<()> {
    let _layout_guard = shared.layout_scan.lock().await;
    let root = clone_root(&shared)?;
    run_moves(&shared, &root, &moves).await?;
    let _ = scan_tx.send(());
    Ok(())
}

/// Moves scanned clones directly to their expected locations without changing their remotes.
pub(super) async fn move_into_place(
    shared: &Shared,
    requests: Vec<LayoutMove>,
    scan_tx: mpsc::UnboundedSender<()>,
) -> Result<String> {
    let _layout_guard = shared.layout_scan.lock().await;
    let root = clone_root(shared)?;
    let paths: HashSet<_> = with_db(shared, |db| db.clone_paths())
        .await?
        .into_iter()
        .collect();
    let mut taken: HashSet<String> = paths.iter().map(|p| p.to_lowercase()).collect();
    let mut seen = HashSet::new();
    let mut moves = Vec::new();
    let mut problems = Vec::new();
    for request in requests {
        if !seen.insert(request.source.clone()) {
            continue;
        }
        let Some(name) = request
            .expected
            .split_once('/')
            .map(|(_, name)| name)
            .filter(|name| !matches!(*name, "" | "." | "..") && !name.contains('/'))
        else {
            problems.push(format!(
                "Invalid destination for {}.",
                request.source.display()
            ));
            continue;
        };
        let Some(source) = request
            .source
            .strip_prefix(&root)
            .ok()
            .and_then(Path::to_str)
            .filter(|path| paths.contains(*path))
        else {
            problems.push(format!(
                "{} is no longer a known clone under the current clone root.",
                request.source.display()
            ));
            continue;
        };
        if request.source.is_symlink()
            || !request
                .source
                .join(".git")
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_dir())
        {
            problems.push(format!(
                "{} is missing or isn't a standalone clone under the current clone root.",
                request.source.display()
            ));
            continue;
        }
        let owner = request.owner.as_deref();
        if layout::is_in_place(source, name, owner) {
            continue;
        }
        let destination = layout::assign_path(&root, &taken, name, owner);
        taken.insert(destination.to_lowercase());
        moves.push(ImportMove {
            source: request.source,
            destination,
            rename_origin: false,
        });
    }

    let mut moved = 0;
    if !moves.is_empty() {
        let run = run_moves(shared, &root, &moves).await?;
        let mut completed = Vec::new();
        for (index, planned) in moves.iter().enumerate() {
            if matches!(run.status(index), TargetStatus::Exited { code: 0, .. })
                || (!planned.source.exists()
                    && root.join(&planned.destination).join(".git").is_dir())
            {
                let source = planned
                    .source
                    .strip_prefix(&root)?
                    .to_str()
                    .expect("validated source");
                completed.push((source.to_owned(), planned.destination.clone()));
            }
        }
        moved = completed.len();
        let recorded = with_db(shared, move |db| db.record_clone_moves(&completed)).await;
        let _ = scan_tx.send(());
        recorded?;
        if moved < moves.len() {
            problems.push(format!(
                "{} of {} moves did not finish. See the Runner tab for details.",
                moves.len() - moved,
                moves.len(),
            ));
        }
    }
    let message = format!(
        "Moved {moved} {} into place.",
        if moved == 1 { "repo" } else { "repos" }
    );
    if !problems.is_empty() {
        bail!("{message} {}", problems.join(" "));
    }
    Ok(message)
}

async fn run_moves(shared: &Shared, root: &Path, moves: &[ImportMove]) -> Result<Arc<Run>> {
    if moves.is_empty() {
        bail!("Nothing selected to move.");
    }
    let config = lock(&shared.config).clone();
    let targets: Vec<Target> = moves
        .iter()
        .map(|m| {
            let rename = if m.rename_origin {
                config.remotes.default_name.clone()
            } else {
                String::new()
            };
            Target {
                name: m.destination.clone(),
                path: root.to_path_buf(),
                tags: Vec::new(),
                env: vec![
                    (
                        "REPOSITORY_DEPOT_SOURCE".to_owned(),
                        m.source.display().to_string(),
                    ),
                    ("REPOSITORY_DEPOT_DEST".to_owned(), m.destination.clone()),
                    ("REPOSITORY_DEPOT_RENAME_ORIGIN".to_owned(), rename),
                ],
            }
        })
        .collect();
    let count = targets.len();
    let spec = RunSpec {
        title: format!(
            "Move {count} {} into place",
            if count == 1 { "repo" } else { "repos" }
        ),
        command: MOVE_SCRIPT.to_owned(),
        shell: "/bin/sh".to_owned(),
        targets,
        // Renames are instant; copies across disks are heavy, so keep it to two.
        parallel: 2,
        timeout: None,
        line_limit: config.runner.line_limit as usize,
        colors: false,
        input: crate::jobs::RunInput::Closed,
    };
    let (run, handle) = start_run(shared, spec, None);
    handle.await?;
    Ok(run)
}
