//! The Repositories tab: local clones and GitHub repos, Ignored, Forks, Problems, Tags and Add.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use eframe::egui;
use egui_extras::{Column, TableBuilder, TableRow};

use crate::backend::{CreateRepo, CreatedRepo, ImportMove, LauncherInfo, LayoutMove, SyncReport};
use crate::db::github::RepoSummary;
use crate::db::{Catalog, ForkDecision, RepoRow};
use crate::git::import::ImportPreview;
use crate::git::scan::{CloneInfo, MainRemote, Problem, ScanResult};
use crate::git::status::Status;
use crate::launch::LaunchMode;
use crate::layout;
use crate::tags::query::{self, Query};
use crate::tags::{CloneFacts, Rule, RuleTarget, TagCount, TagIndex};
use crate::ui::add::AddPage;
use crate::ui::filter::{Filter, Item, keep_together};
use crate::ui::remote_list::{
    self, ForkShow, ForksContext, ForksState, SortKey as RepoColumn, SourceFilter,
};
use crate::ui::selection::{Extras, PanelContext, Rows, Selection, SelectionPanel, Targets};
use crate::ui::tags::{TagsAction, TagsContext, TagsPage, tag_summary};
use crate::ui::{present_first, sort_header, thousands};

#[derive(Debug, PartialEq, Eq)]
pub enum ReposAction {
    Rescan,
    SetMainRemote {
        clone_id: i64,
        remote: Option<String>,
    },
    ForgetClone(i64),
    OpenSettings,
    OpenRunner,
    Sync,
    Clone(Vec<i64>),
    SetIgnored {
        repo_ids: Vec<i64>,
        ignored: bool,
    },
    SetForkDecision {
        fork_id: i64,
        parent_id: i64,
        decision: ForkDecision,
    },
    AddManual(String),
    RemoveManualOwner(String),
    SetRemote {
        path: PathBuf,
        name: String,
        url: String,
        add: bool,
    },
    PickImportFolder,
    /// Plan an import: search `folder`, or take `paths` as the repos to move.
    PreviewImport {
        folder: Option<PathBuf>,
        paths: Vec<PathBuf>,
    },
    CreateRepo(CreateRepo),
    LoadRepositoryOrganizations {
        request: u64,
        account: String,
    },
    ImportUrl(String),
    Import(Vec<ImportMove>),
    MoveIntoPlace(Vec<LayoutMove>),
    /// Tag changes, for a clone from its details or for the selected rows.
    Tags(TagsAction),
    /// Open the selected clones in an editor or another app.
    Open {
        launcher: String,
        mode: LaunchMode,
        clone_ids: Vec<i64>,
    },
    /// Open the Runner with these clones as the targets.
    RunOn {
        label: String,
        clone_ids: Vec<i64>,
    },
}

pub struct ReposContext<'a> {
    pub has_clone_root: bool,
    /// Remote names from the settings.
    pub default_remote: &'a str,
    pub upstream_name: &'a str,
    /// Tags of clones, by clone ID.
    pub tags: &'a TagIndex,
    /// Tags of repos that aren't cloned (Remote List and Ignored), by repo ID.
    pub repo_tags: &'a TagIndex,
    pub rules: &'a [Rule],
    /// What rules see about each clone, for the rule editor's preview.
    pub facts: &'a [CloneFacts],
    pub launchers: &'a [LauncherInfo],
    /// Ask before opening more windows than this.
    pub confirm_over: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    All,
    Ignored,
    Forks,
    Problems,
    Tags,
    Add,
}

impl View {
    fn title(self) -> &'static str {
        match self {
            View::All => "All Repositories",
            View::Ignored => "Ignored",
            View::Forks => "Forks",
            View::Problems => "Problems",
            View::Tags => "Tags",
            View::Add => "Add",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Show {
    All,
    Changes,
    OutOfSync,
    Stashes,
    Problems,
}

impl Show {
    const ALL: [Show; 5] = [
        Show::All,
        Show::Changes,
        Show::OutOfSync,
        Show::Stashes,
        Show::Problems,
    ];

    fn label(self) -> &'static str {
        match self {
            Show::All => "All clones",
            Show::Changes => "Uncommitted changes",
            Show::OutOfSync => "Ahead, behind or upstream gone",
            Show::Stashes => "Has stashes",
            Show::Problems => "Has problems",
        }
    }

    fn matches(self, clone: &CloneInfo) -> bool {
        let status = clone.status.as_ref().ok();
        match self {
            Show::All => true,
            Show::Changes => status.is_some_and(|s| s.total_changes() > 0),
            Show::OutOfSync => status.is_some_and(Status::out_of_sync),
            Show::Stashes => status.is_some_and(|s| s.stashes > 0),
            Show::Problems => !clone.problems.is_empty(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Folder,
    Branch,
    Changes,
    Sync,
    Stash,
    Tags,
    Problems,
    Remote(RepoColumn),
}

impl SortKey {
    fn title(self) -> &'static str {
        match self {
            Self::Name => "Repository",
            Self::Folder => "Folder",
            Self::Branch => "Branch",
            Self::Changes => "Changes",
            Self::Sync => "Sync",
            Self::Stash => "Stash",
            Self::Tags => "Tags",
            Self::Problems => "Problems",
            Self::Remote(key) => key.title(),
        }
    }

    fn column(self) -> Column {
        let (width, min) = match self {
            Self::Name => (245.0, 135.0),
            Self::Folder | Self::Tags | Self::Remote(RepoColumn::Sources) => (135.0, 70.0),
            Self::Branch => (100.0, 60.0),
            Self::Changes | Self::Sync | Self::Remote(RepoColumn::Stars) => (65.0, 55.0),
            Self::Stash => (50.0, 45.0),
            Self::Problems | Self::Remote(RepoColumn::Description) => (160.0, 110.0),
            Self::Remote(_) => (100.0, 75.0),
        };
        Column::initial(width)
            .at_least(min)
            .clip(true)
            .resizable(true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RowId {
    Clone(i64),
    Remote(i64),
}

#[derive(Clone, Copy)]
enum RepositoryRow<'a> {
    Clone(&'a CloneInfo),
    Remote(&'a RepoRow),
}

impl RepositoryRow<'_> {
    fn id(self) -> RowId {
        match self {
            Self::Clone(clone) => RowId::Clone(clone.id),
            Self::Remote(repo) => RowId::Remote(repo.id),
        }
    }

    fn name(self) -> String {
        match self {
            Self::Clone(clone) => clone.display_name(),
            Self::Remote(repo) => repo.full_name(),
        }
    }
}

/// Problem groups, in the order the Problems view shows them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ProblemKind {
    NoMainRemote,
    Renamed,
    MissingUpstream,
    NoRemotes,
    NotHosted,
    OtherHost,
    OutOfLayout,
    UnqualifiedFolder,
    NotOnGitHub,
    NotListed,
    GitError,
}

impl ProblemKind {
    const ALL: [ProblemKind; 11] = [
        ProblemKind::NoMainRemote,
        ProblemKind::Renamed,
        ProblemKind::MissingUpstream,
        ProblemKind::OutOfLayout,
        ProblemKind::NotOnGitHub,
        ProblemKind::NotListed,
        ProblemKind::NoRemotes,
        ProblemKind::UnqualifiedFolder,
        ProblemKind::NotHosted,
        ProblemKind::OtherHost,
        ProblemKind::GitError,
    ];

    fn of(problem: &Problem) -> Self {
        match problem {
            Problem::NoRemotes => ProblemKind::NoRemotes,
            Problem::NoMainRemote => ProblemKind::NoMainRemote,
            Problem::NotHosted { .. } => ProblemKind::NotHosted,
            Problem::OtherHost { .. } => ProblemKind::OtherHost,
            Problem::OutOfLayout { .. } => ProblemKind::OutOfLayout,
            Problem::UnqualifiedFolder { .. } => ProblemKind::UnqualifiedFolder,
            Problem::GitError { .. } => ProblemKind::GitError,
            Problem::NotListed => ProblemKind::NotListed,
            Problem::NotOnGitHub => ProblemKind::NotOnGitHub,
            Problem::Renamed { .. } => ProblemKind::Renamed,
            Problem::MissingUpstream { .. } => ProblemKind::MissingUpstream,
        }
    }

    fn title(self) -> &'static str {
        match self {
            ProblemKind::NoMainRemote => "Main remote not chosen",
            ProblemKind::Renamed => "Renamed or moved on GitHub",
            ProblemKind::MissingUpstream => "Linked forks without an upstream remote",
            ProblemKind::NoRemotes => "No remotes",
            ProblemKind::NotHosted => "Main remote isn't a hosted repo",
            ProblemKind::OtherHost => "On another host",
            ProblemKind::OutOfLayout => "Outside the layout",
            ProblemKind::UnqualifiedFolder => "Shared repository names",
            ProblemKind::NotOnGitHub => "Gone from GitHub",
            ProblemKind::NotListed => "Not in any source",
            ProblemKind::GitError => "git couldn't read these",
        }
    }

    fn help(self) -> &'static str {
        match self {
            ProblemKind::Renamed => {
                "Their main remote still uses the old name. GitHub redirects it for now; point \
                 the remote at the new name to be safe, then move the folder from \
                 Outside the layout."
            }
            ProblemKind::MissingUpstream => {
                "These forks are linked, but their clones have no remote for the parent. Add it, \
                 or make the fork Separate in Forks."
            }
            ProblemKind::NotOnGitHub => {
                "GitHub says these don't exist, or the token can't see them (deleted, made \
                 private, or in an org that needs SSO approval for the token)."
            }
            ProblemKind::NotListed => {
                "Clones of GitHub repos that none of your sources list. Add one by hand to keep \
                 it in your lists, or leave it be."
            }
            ProblemKind::NoMainRemote => {
                "These have several remotes, and none has the default remote name or is called \
                 origin. Pick the remote that says which repo the folder is."
            }
            ProblemKind::NoRemotes => {
                "Local-only repos. They stay listed, but can't be matched to anything on GitHub."
            }
            ProblemKind::NotHosted => {
                "The main remote is a local path or a URL this app can't read."
            }
            ProblemKind::OtherHost => {
                "The main remote isn't on GitHub. These still count as clones and can be tagged."
            }
            ProblemKind::OutOfLayout => {
                "Move these clones into the layout. GitHub name clashes use +owner, followed by a number if needed."
            }
            ProblemKind::UnqualifiedFolder => {
                "Add the GitHub owner to these folder names to distinguish same-named checkouts."
            }
            ProblemKind::GitError => "git failed when reading these folders.",
        }
    }

    fn field(self) -> Option<(&'static str, f32)> {
        Some(match self {
            Self::NoMainRemote => ("Configured remotes", 125.0),
            Self::Renamed => ("New repository", 105.0),
            Self::MissingUpstream => ("Parent repository", 115.0),
            Self::OutOfLayout => ("Expected folder", 110.0),
            Self::UnqualifiedFolder => ("Suggested folder", 110.0),
            Self::NotHosted => ("Remote URL", 85.0),
            Self::OtherHost => ("Host", 65.0),
            Self::GitError => ("Git error", 115.0),
            Self::NoRemotes | Self::NotOnGitHub | Self::NotListed => return None,
        })
    }

    fn actions_width(self) -> f32 {
        match self {
            Self::NoMainRemote => 255.0,
            Self::MissingUpstream => 240.0,
            Self::OutOfLayout => 205.0,
            Self::UnqualifiedFolder => 160.0,
            Self::Renamed => 190.0,
            Self::NotListed => 160.0,
            _ => 65.0,
        }
    }
}

/// Which sections the Problems view shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ProblemShow {
    All,
    Missing,
    Kind(ProblemKind),
    Strays,
}

impl ProblemShow {
    fn options() -> impl Iterator<Item = ProblemShow> {
        [ProblemShow::All, ProblemShow::Missing]
            .into_iter()
            .chain(ProblemKind::ALL.map(ProblemShow::Kind))
            .chain([ProblemShow::Strays])
    }

    fn label(self) -> &'static str {
        match self {
            ProblemShow::All => "All problems",
            ProblemShow::Missing => "Missing folders",
            ProblemShow::Kind(kind) => kind.title(),
            ProblemShow::Strays => "Not git repos",
        }
    }

    fn shows(self, section: ProblemShow) -> bool {
        self == ProblemShow::All || self == section
    }
}

const MISSING_HELP: &str = "An earlier scan found these, but their folder is gone. A folder moved \
    within the clone root is matched back to its old entry by its main remote. Forget removes the \
    entry and its tags.";
const STRAYS_HELP: &str = "Folders under the clone root that aren't git repos. Only \
    <letter>/<name> is scanned, so repos deeper inside these aren't seen; Add can find them.";

struct RepositoryList {
    selection: Selection<RowId>,
    sort: SortKey,
    descending: bool,
}

impl RepositoryList {
    fn new() -> Self {
        Self {
            selection: Selection::new(),
            sort: SortKey::Name,
            descending: false,
        }
    }
}

pub struct ReposPage {
    view: View,
    /// The search, language and hide toggles every view but Tags and Add shares.
    filter: Filter,
    /// A tag query for All Repositories and Ignored, like `work AND NOT old`.
    tag_filter: String,
    show_remote: bool,
    show_local: bool,
    /// Only remote or ignored repos from this source.
    source: SourceFilter,
    /// Local Clones: which clones to list.
    show: Show,
    /// Local Clones: branch names, like `main, dev` or `!main`.
    branch: String,
    /// Forks: which forks to list.
    fork_show: ForkShow,
    /// Problems: which sections to list.
    problem_show: ProblemShow,
    /// Every language a synced repo has, for the language menu.
    languages: Vec<String>,
    repositories: RepositoryList,
    /// Problems' selection, by clone ID.
    problems_selection: Selection,
    /// On the right of each list but Tags and Add, for acting on the selection.
    panel: SelectionPanel,
    /// `Some((done, total))` while a scan runs.
    scanning: Option<(usize, usize)>,
    result: Option<Result<ScanResult, String>>,
    action_error: Option<String>,
    notice: Option<String>,
    layout_move_pending: bool,
    /// `Some(latest progress message)` while a sync runs.
    syncing: Option<String>,
    catalog: Option<Catalog>,
    ignored: RepositoryList,
    /// Repo IDs with a clone run in progress.
    cloning: HashSet<i64>,
    forks: ForksState,
    /// IDs of ignored repos, to tell which clones are of one.
    ignored_repos: HashSet<i64>,
    add: AddPage,
    /// The Tags view: the rules, their search and the rule editor.
    tags: TagsPage,
}

impl ReposPage {
    pub fn new() -> Self {
        Self {
            view: View::All,
            filter: Filter::new(),
            tag_filter: String::new(),
            show_remote: true,
            show_local: true,
            source: SourceFilter::Any,
            show: Show::All,
            branch: String::new(),
            fork_show: ForkShow::All,
            problem_show: ProblemShow::All,
            languages: Vec::new(),
            repositories: RepositoryList::new(),
            problems_selection: Selection::new(),
            panel: SelectionPanel::new(),
            scanning: None,
            result: None,
            action_error: None,
            notice: None,
            layout_move_pending: false,
            syncing: None,
            catalog: None,
            ignored: RepositoryList::new(),
            cloning: HashSet::new(),
            forks: ForksState::new(),
            ignored_repos: HashSet::new(),
            add: AddPage::new(),
            tags: TagsPage::new(),
        }
    }

    pub fn sync_started(&mut self) {
        self.syncing = Some("Starting…".to_owned());
    }

    pub fn sync_progress(&mut self, message: String) {
        self.syncing = Some(message);
    }

    /// The sync's summary goes to the log; only a failure is shown here too.
    pub fn sync_finished(&mut self, result: Result<SyncReport, String>) {
        self.syncing = None;
        if let Err(e) = result {
            self.action_error = Some(format!("Sync failed: {e}"));
        }
    }

    pub fn set_catalog(&mut self, catalog: Catalog) {
        let remote_ids: HashSet<_> = catalog
            .inbox
            .iter()
            .chain(&catalog.ignored_remote)
            .map(|r| r.id)
            .collect();
        self.repositories.selection.retain_where(|id| match id {
            RowId::Remote(id) => remote_ids.contains(id),
            RowId::Clone(_) => true,
        });
        self.ignored_repos = catalog.ignored.iter().map(|r| r.id).collect();
        self.ignored
            .selection
            .retain_where(|id| matches!(id, RowId::Remote(id) if self.ignored_repos.contains(id)));
        let forks: Vec<i64> = catalog.forks.iter().map(|f| f.fork_id).collect();
        self.forks.selection.retain(&forks);
        let mut languages: Vec<String> = catalog
            .summaries
            .values()
            .filter_map(|s| s.language.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        languages.sort_by_key(|l| l.to_lowercase());
        self.languages = languages;
        self.catalog = Some(catalog);
    }

    pub fn clones_finished(&mut self, repo_ids: &[i64]) {
        for id in repo_ids {
            self.cloning.remove(id);
        }
    }

    pub fn repo_created(&mut self, result: Result<CreatedRepo, String>) {
        self.add.repo_created(result);
    }

    pub fn set_github_account(&mut self, login: Option<&str>) {
        self.add.set_github_account(login);
    }

    pub fn repository_organizations(&mut self, request: u64, result: Result<Vec<String>, String>) {
        self.add.repository_organizations(request, result);
    }

    pub fn import_searching(&mut self) {
        self.add.searching();
    }

    pub fn import_preview(&mut self, preview: Result<ImportPreview, String>) {
        self.add.set_preview(preview);
    }

    pub fn import_url_finished(&mut self, result: Result<String, String>) {
        self.add.url_finished(result);
    }

    pub fn layout_moves_finished(&mut self, result: Result<String, String>) {
        self.layout_move_pending = false;
        match result {
            Ok(message) => self.notice(message),
            Err(message) => self.action_failed(message),
        }
    }

    /// A folder was picked for import: show Add while the app starts the search.
    pub fn import_folder_picked(&mut self, path: &std::path::Path) {
        self.add.set_folder(path);
        self.view = View::Add;
    }

    pub fn notice(&mut self, message: String) {
        self.notice = Some(message);
    }

    pub fn scan_started(&mut self) {
        self.scanning = Some((0, 0));
    }

    pub fn scan_progress(&mut self, done: usize, total: usize) {
        self.scanning = Some((done, total));
    }

    pub fn scan_finished(&mut self, result: Result<ScanResult, String>) {
        self.scanning = None;
        if let Ok(scan) = &result {
            let ids: Vec<i64> = scan.clones.iter().map(|c| c.id).collect();
            let present: HashSet<_> = ids.iter().copied().collect();
            self.repositories.selection.retain_where(|id| match id {
                RowId::Clone(id) => present.contains(id),
                RowId::Remote(_) => true,
            });
            self.problems_selection.retain(&ids);
        }
        self.result = Some(result);
    }

    pub fn action_failed(&mut self, message: String) {
        self.action_error = Some(message);
    }

    /// The Remote List, Ignored and Forks lists from the last sync.
    pub fn catalog(&self) -> Option<&Catalog> {
        self.catalog.as_ref()
    }

    /// The clones from the latest successful scan.
    pub fn clones(&self) -> Option<&[CloneInfo]> {
        match &self.result {
            Some(Ok(scan)) => Some(&scan.clones),
            _ => None,
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, cx: ReposContext<'_>) -> Option<ReposAction> {
        let mut action = None;
        // Taken out so the views can borrow them while changing the page's own state.
        let result = self.result.take();
        let catalog = self.catalog.take();
        // Before any text field can take Ctrl+A or Escape for itself.
        if self.selected_count().is_some() {
            self.panel.read_keys(ui);
        }
        let selected_before = self.selected_count();

        self.tabs(ui, result.as_ref(), catalog.as_ref(), &mut action);
        ui.separator();
        if self.view != View::Add {
            self.filters(ui, result.as_ref(), catalog.as_ref(), &cx);
        }
        self.messages(ui, &mut action);
        if self.view != View::Add {
            ui.separator();
        }

        let summaries = catalog.as_ref().map(|c| &c.summaries);
        // Incomplete or invalid tag queries don't hide rows.
        let tag_query = query::parse(self.tag_filter.trim()).ok();
        let valid_query = tag_query.as_ref();
        let tag_group = self.tag_group(valid_query.is_some());
        let panel_cx = PanelContext {
            launchers: cx.launchers,
            confirm_over: cx.confirm_over,
            rows: match self.view {
                View::All => Rows::Mixed,
                View::Problems => Rows::Clones,
                _ => Rows::Repos,
            },
            tag_group: tag_group.as_deref(),
            view: self.view.title(),
        };
        match self.view {
            View::Add => self
                .add
                .show(ui, cx.has_clone_root, cx.default_remote, &mut action),
            View::Tags => {
                let cloned: HashSet<_> = scan_result(result.as_ref())
                    .into_iter()
                    .flat_map(|scan| &scan.clones)
                    .filter_map(|clone| clone.repo_id)
                    .collect();
                let tags_cx = TagsContext {
                    repos: catalog
                        .iter()
                        .flat_map(|c| c.inbox.iter().chain(&c.ignored))
                        .filter(|repo| !cloned.contains(&repo.id))
                        .collect(),
                    facts: cx.facts,
                    index: cx.tags,
                    repo_index: cx.repo_tags,
                    rules: cx.rules,
                };
                if let Some(tags_action) = self.tags.show(ui, tags_cx) {
                    action = Some(ReposAction::Tags(tags_action));
                }
            }
            View::Ignored | View::Forks => {
                self.github_view(
                    ui,
                    (result.as_ref(), catalog.as_ref()),
                    (&cx, valid_query),
                    &panel_cx,
                    &mut action,
                );
            }
            View::All => self.repositories_view(
                ui,
                (result.as_ref(), catalog.as_ref()),
                (&cx, valid_query),
                &panel_cx,
                &mut action,
            ),
            View::Problems => match &result {
                None if self.scanning.is_some() => {
                    ui.weak("Scanning the clone root…");
                }
                None if !cx.has_clone_root => no_clone_root(ui, &mut action),
                None => {
                    ui.weak("Not scanned yet.");
                }
                Some(Err(error)) => {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                    if !cx.has_clone_root {
                        no_clone_root(ui, &mut action);
                    }
                }
                Some(Ok(scan)) => {
                    self.problems_view(ui, (scan, summaries), &cx, &panel_cx, &mut action);
                }
            },
        }

        self.result = result;
        self.catalog = catalog;
        // The Selection button above the list was drawn with the count from before.
        if self.selected_count() != selected_before {
            ui.ctx().request_repaint();
        }
        self.panel.end_frame(ui);
        match &action {
            Some(ReposAction::PreviewImport { folder, .. }) => {
                self.view = View::Add;
                if let Some(folder) = folder {
                    self.add.set_folder(folder);
                }
            }
            Some(ReposAction::Import(moves)) => {
                self.add.moves_started();
                self.notice = Some(format!(
                    "Moving {} into place. Progress is in the Runner tab.",
                    plural(moves.len() as u32, "repo", "repos")
                ));
            }
            Some(ReposAction::MoveIntoPlace(_)) => self.layout_move_pending = true,
            _ => {}
        }
        if let Some(ReposAction::Clone(ids)) = &action {
            self.cloning.extend(ids.iter().copied());
            self.notice = Some(format!(
                "Cloning {}. Progress is in the Runner tab.",
                plural(ids.len() as u32, "repo", "repos")
            ));
        }
        action
    }

    /// Errors and notices.
    fn messages(&mut self, ui: &mut egui::Ui, action: &mut Option<ReposAction>) {
        if self.layout_move_pending {
            ui.weak("Moving repositories into place…");
        }
        if let Some(error) = &self.action_error {
            let mut dismiss = false;
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(ui.visuals().error_fg_color, error);
                dismiss = ui.small_button("Dismiss").clicked();
            });
            if dismiss {
                self.action_error = None;
            }
        }
        if let Some(notice) = &self.notice {
            let mut dismiss = false;
            ui.horizontal(|ui| {
                ui.label(notice);
                if notice.contains("Runner tab") && ui.small_button("Open Runner").clicked() {
                    *action = Some(ReposAction::OpenRunner);
                }
                dismiss = ui.small_button("Dismiss").clicked();
            });
            if dismiss {
                self.notice = None;
            }
        }
    }

    /// The current view's selection count, if its rows can be selected.
    fn selected_count(&self) -> Option<usize> {
        Some(match self.view {
            View::All => self.repositories.selection.len(),
            View::Ignored => self.ignored.selection.len(),
            View::Forks => self.forks.selection.len(),
            View::Problems => self.problems_selection.len(),
            View::Tags | View::Add => return None,
        })
    }

    /// The tag query, when it's the only filter narrowing the view (the toggles aside).
    fn tag_group(&self, query_valid: bool) -> Option<String> {
        let tag = self.tag_filter.trim();
        let only_tags = match self.view {
            View::All => {
                (!self.show_remote || self.source == SourceFilter::Any)
                    && (!self.show_local
                        || (self.show == Show::All && self.branch.trim().is_empty()))
            }
            View::Ignored => self.source == SourceFilter::Any,
            View::Forks | View::Problems | View::Tags | View::Add => false,
        };
        (only_tags && query_valid && !tag.is_empty() && !self.filter.has_text())
            .then(|| tag.to_owned())
    }

    fn github_view(
        &mut self,
        ui: &mut egui::Ui,
        (result, catalog): (Option<&Result<ScanResult, String>>, Option<&Catalog>),
        (cx, tag_query): (&ReposContext<'_>, Option<&Query>),
        panel_cx: &PanelContext<'_>,
        action: &mut Option<ReposAction>,
    ) {
        let Some(catalog) = catalog else {
            ui.weak("Loading…");
            return;
        };
        if catalog.last_sync.is_none() && catalog.relevant == 0 {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.3);
                ui.heading("Not synced yet");
                ui.weak("Sync with GitHub to list your repos here.");
                ui.add_space(6.0);
                if ui
                    .add_enabled(
                        self.syncing.is_none(),
                        egui::Button::new("Sync with GitHub"),
                    )
                    .clicked()
                {
                    *action = Some(ReposAction::Sync);
                }
            });
            return;
        }
        if self.view == View::Ignored {
            self.repositories_view(
                ui,
                (result, Some(catalog)),
                (cx, tag_query),
                panel_cx,
                action,
            );
        } else {
            let forks = ForksContext {
                matcher: &self.filter.matcher(true),
                show: self.fork_show,
                ignored: &self.ignored_repos,
                clones: scan_result(result).map_or(&[][..], |s| &s.clones),
            };
            remote_list::forks_view(
                ui,
                catalog,
                &forks,
                &mut self.forks,
                (&mut self.panel, panel_cx),
                action,
            );
        }
    }

    /// The view tabs, with Sync and Rescan (and their progress) on the right.
    fn tabs(
        &mut self,
        ui: &mut egui::Ui,
        result: Option<&Result<ScanResult, String>>,
        catalog: Option<&Catalog>,
        action: &mut Option<ReposAction>,
    ) {
        ui.horizontal_wrapped(|ui| {
            let count = |n: usize| thousands(n as u64);
            let repos = repository_count(catalog, scan_result(result));
            ui.selectable_value(
                &mut self.view,
                View::All,
                format!("All Repositories ({})", count(repos)),
            )
            .on_hover_text("Total distinct repositories from local clones and the remote list");
            if let Some(catalog) = catalog {
                ui.selectable_value(
                    &mut self.view,
                    View::Ignored,
                    format!("Ignored ({})", count(catalog.ignored.len())),
                );
                ui.selectable_value(
                    &mut self.view,
                    View::Forks,
                    format!("Forks ({})", count(catalog.forks.len())),
                );
            }
            let problems = match result {
                Some(Ok(scan)) => format!("Problems ({})", count(scan.problem_count())),
                _ => "Problems".to_owned(),
            };
            ui.selectable_value(&mut self.view, View::Problems, problems);
            ui.selectable_value(&mut self.view, View::Tags, "Tags");
            ui.selectable_value(&mut self.view, View::Add, "Add");

            keep_together(ui, 200.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(self.scanning.is_none(), egui::Button::new("Rescan"))
                    .on_hover_text("Look at the clone root again")
                    .clicked()
                {
                    *action = Some(ReposAction::Rescan);
                }
                if ui
                    .add_enabled(
                        self.syncing.is_none(),
                        egui::Button::new("Sync with GitHub"),
                    )
                    .on_hover_text("Fetch your repos from every source enabled in Settings")
                    .clicked()
                {
                    *action = Some(ReposAction::Sync);
                }

                // Work in progress. When it's done, the log says how it went.
                if let Some((done, total)) = self.scanning {
                    ui.spinner();
                    if total > 0 {
                        ui.label(format!("Scanning… {done} / {total}"));
                    } else {
                        ui.label("Scanning…");
                    }
                }
                if let Some(message) = &self.syncing {
                    ui.spinner();
                    ui.add(egui::Label::new(format!("Syncing: {message}")).truncate());
                }
            });
        });
    }

    /// Shared filters above the controls for the current view.
    fn filters(
        &mut self,
        ui: &mut egui::Ui,
        result: Option<&Result<ScanResult, String>>,
        catalog: Option<&Catalog>,
        cx: &ReposContext<'_>,
    ) {
        let scan = scan_result(result);
        let ignored_hover = match self.view {
            View::All => Some("Leave out ignored repositories and their clones"),
            View::Problems => Some("Leave out clones of ignored repositories"),
            View::Forks => Some("Leave out forks you ignored"),
            View::Ignored | View::Tags | View::Add => None,
        };
        if self.view != View::Tags {
            ui.horizontal_wrapped(|ui| {
                self.filter.controls(ui, &self.languages, ignored_hover);
                if matches!(self.view, View::All | View::Ignored) {
                    ui.separator();
                    let width = if self.any_filter() { 340.0 } else { 225.0 };
                    keep_together(ui, width);
                    self.tag_filter_field(ui, cx, (scan, catalog));
                }
                self.clear_filters_button(ui);
            });
        }

        let selected = self.selected_count();
        egui::Frame::new()
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(4.0)
            .inner_margin(egui::Margin::symmetric(6, 3))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(count) = selected {
                            self.panel.toggle(ui, count);
                            ui.separator();
                        }
                        let wrapped =
                            egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true);
                        ui.with_layout(wrapped, |ui| self.view_filters(ui, scan));
                    });
                });
            });
    }

    fn view_filters(&mut self, ui: &mut egui::Ui, scan: Option<&ScanResult>) {
        if self.view != View::All {
            ui.strong(self.view.title());
            ui.separator();
        }
        match self.view {
            View::All => {
                keep_together(ui, 245.0);
                ui.horizontal(|ui| {
                    ui.checkbox(
                        &mut self.show_remote,
                        egui::RichText::new("Remote").strong(),
                    )
                    .on_hover_text("Show remote repositories");
                    ui.add_enabled_ui(self.show_remote, |ui| self.source_field(ui));
                });
                ui.separator();
                keep_together(ui, 245.0);
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.show_local, egui::RichText::new("Local").strong())
                        .on_hover_text("Show local clones");
                    ui.add_enabled_ui(self.show_local, |ui| {
                        combo(
                            ui,
                            ("Show", "repos_show"),
                            &mut self.show,
                            Show::ALL.map(|s| (s, s.label())),
                        );
                    });
                });
                keep_together(ui, 220.0);
                ui.add_enabled_ui(self.show_local, |ui| self.branch_field(ui, scan));
            }
            View::Ignored => self.source_field(ui),
            View::Forks => {
                combo(
                    ui,
                    ("Show", "forks_show"),
                    &mut self.fork_show,
                    ForkShow::ALL.map(|s| (s, s.label())),
                );
            }
            View::Problems => {
                combo(
                    ui,
                    ("Show", "problems_show"),
                    &mut self.problem_show,
                    ProblemShow::options().map(|s| (s, s.label())),
                );
            }
            View::Tags => {
                keep_together(ui, 280.0);
                self.tags.search_field(ui);
                self.clear_filters_button(ui);
            }
            View::Add => {}
        }
    }

    fn source_field(&mut self, ui: &mut egui::Ui) {
        combo(
            ui,
            ("Source", "repos_source"),
            &mut self.source,
            SourceFilter::ALL.map(|s| (s, s.label())),
        );
    }

    fn clear_filters_button(&mut self, ui: &mut egui::Ui) {
        if self.any_filter() {
            ui.separator();
            if ui
                .button("Clear filters")
                .on_hover_text("Reset the search and filters")
                .clicked()
            {
                self.clear_filters();
            }
        }
    }

    /// Something narrows the current view, besides the toggles.
    fn any_filter(&self) -> bool {
        match self.view {
            View::Tags => return self.tags.has_search(),
            View::Add => return false,
            _ => {}
        }
        self.filter.has_text()
            || match self.view {
                View::All => {
                    self.source != SourceFilter::Any
                        || self.show != Show::All
                        || !self.branch.trim().is_empty()
                        || !self.tag_filter.trim().is_empty()
                }
                View::Ignored => {
                    self.source != SourceFilter::Any || !self.tag_filter.trim().is_empty()
                }
                View::Forks => self.fork_show != ForkShow::All,
                View::Problems => self.problem_show != ProblemShow::All,
                View::Tags | View::Add => false,
            }
    }

    /// Clears what narrows the current view: in Tags its search, elsewhere the shared fields
    /// and every view's own filters.
    fn clear_filters(&mut self) {
        if self.view == View::Tags {
            self.tags.clear_search();
            return;
        }
        self.filter.clear_text();
        self.tag_filter.clear();
        self.source = SourceFilter::Any;
        self.show = Show::All;
        self.branch.clear();
        self.fork_show = ForkShow::All;
        self.problem_show = ProblemShow::All;
    }

    /// Local Clones: the branch field, with a menu of the branches clones are on.
    fn branch_field(&mut self, ui: &mut egui::Ui, scan: Option<&ScanResult>) {
        let label = ui.label("Branch");
        ui.add(
            egui::TextEdit::singleline(&mut self.branch)
                .hint_text("main, or !main")
                .desired_width(130.0),
        )
        .labelled_by(label.id)
        .on_hover_text(
            "Part of a branch name. Separate several with commas to match any of them; \
             start one with ! to leave out branches that have it.",
        );
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for clone in scan.map_or(&[][..], |s| &s.clones) {
            if let Ok(Status {
                branch: Some(branch),
                ..
            }) = &clone.status
            {
                *counts.entry(branch).or_default() += 1;
            }
        }
        let mut branches: Vec<(&str, usize)> = counts.into_iter().collect();
        branches.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        ui.menu_button("⏷", |ui| {
            if branches.is_empty() {
                ui.weak("No branches yet");
            }
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    for (branch, count) in branches {
                        ui.horizontal(|ui| {
                            if ui
                                .button(branch)
                                .on_hover_text(format!(
                                    "On {branch} ({})",
                                    plural(count as u32, "clone", "clones")
                                ))
                                .clicked()
                            {
                                self.branch = branch.to_owned();
                                ui.close();
                            }
                            if ui
                                .small_button("not")
                                .on_hover_text(format!("On any branch but {branch}"))
                                .clicked()
                            {
                                self.branch = format!("!{branch}");
                                ui.close();
                            }
                            ui.weak(thousands(count as u64));
                        });
                    }
                });
        })
        .response
        .on_hover_text("Pick a branch");
    }

    /// How many of this view's repos or clones have each tag, and how many have none, before
    /// the search and filters narrow it down ("Hide ignored" aside).
    fn tag_counts(
        &self,
        cx: &ReposContext<'_>,
        scan: Option<&ScanResult>,
        catalog: Option<&Catalog>,
    ) -> (BTreeMap<String, TagCount>, usize) {
        let clones = scan.map_or(&[][..], |s| &s.clones);
        let mut counts = BTreeMap::new();
        let mut untagged = cx.repo_tags.count_into(
            self.remote_repos(catalog, clones).map(|repo| repo.id),
            &mut counts,
        );
        if self.view == View::All && self.show_local {
            let ids = clones
                .iter()
                .filter(|c| !(self.filter.hide_ignored && self.is_ignored(c)))
                .map(|c| c.id);
            untagged += cx.tags.count_into(ids, &mut counts);
        }
        (counts, untagged)
    }

    /// The tag query field, with a menu of known tags.
    fn tag_filter_field(
        &mut self,
        ui: &mut egui::Ui,
        cx: &ReposContext<'_>,
        (scan, catalog): (Option<&ScanResult>, Option<&Catalog>),
    ) {
        let label = ui.label("Tags");
        ui.add(
            egui::TextEdit::singleline(&mut self.tag_filter)
                .hint_text("work AND NOT old")
                .desired_width(155.0),
        )
        .labelled_by(label.id)
        .on_hover_text(
            "Tag names, combined with AND, OR, NOT and parentheses. \
             untagged matches repos with no tags at all.",
        );
        let known: BTreeSet<&str> = cx
            .tags
            .counts
            .keys()
            .chain(cx.repo_tags.counts.keys())
            .map(String::as_str)
            .collect();
        ui.menu_button("⏷", |ui| {
            let (counts, untagged) = self.tag_counts(cx, scan, catalog);
            ui.horizontal(|ui| {
                if ui
                    .button("untagged")
                    .on_hover_text("Repos with no tags at all")
                    .clicked()
                {
                    self.tag_filter = "untagged".to_owned();
                    ui.close();
                }
                ui.weak(thousands(untagged as u64));
            });
            ui.separator();
            if known.is_empty() {
                ui.weak("No tags yet");
            }
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    for tag in &known {
                        ui.horizontal(|ui| {
                            if ui
                                .button(*tag)
                                .on_hover_text(format!("Has {tag}"))
                                .clicked()
                            {
                                self.tag_filter = (*tag).to_owned();
                                ui.close();
                            }
                            if ui
                                .small_button("not")
                                .on_hover_text(format!("Doesn't have {tag}"))
                                .clicked()
                            {
                                self.tag_filter = format!("NOT {tag}");
                                ui.close();
                            }
                            let count = counts.get(*tag).copied().unwrap_or_default();
                            ui.weak(thousands(count.total as u64))
                                .on_hover_text(format!(
                                    "{} here: {} manual, {} from rules",
                                    thousands(count.total as u64),
                                    count.manual,
                                    count.auto
                                ));
                        });
                    }
                });
        })
        .response
        .on_hover_text("Pick a tag");
        let parsed = (!self.tag_filter.trim().is_empty()).then(|| query::parse(&self.tag_filter));
        match parsed.as_ref() {
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().warn_fg_color, error);
            }
            Some(Ok(query)) => {
                let unknown: Vec<&str> = query
                    .tags()
                    .into_iter()
                    .filter(|t| !known.contains(t))
                    .collect();
                if !unknown.is_empty() {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("No repo has the tag {}", unknown.join(", ")),
                    );
                }
            }
            None => {}
        }
    }

    /// The clone's main repo is ignored.
    fn is_ignored(&self, clone: &CloneInfo) -> bool {
        clone
            .repo_id
            .is_some_and(|id| self.ignored_repos.contains(&id))
    }

    fn repositories_view(
        &mut self,
        ui: &mut egui::Ui,
        (result, catalog): (Option<&Result<ScanResult, String>>, Option<&Catalog>),
        (cx, tag_query): (&ReposContext<'_>, Option<&Query>),
        panel_cx: &PanelContext<'_>,
        action: &mut Option<ReposAction>,
    ) {
        let scan = scan_result(result);
        let clones = scan.map_or(&[][..], |s| &s.clones);
        let ignored = self.view == View::Ignored;
        let show_local = self.show_local && !ignored;
        let matcher = self.filter.matcher(!ignored);

        let mut rows = Vec::new();
        if show_local {
            let summaries = catalog.map(|c| &c.summaries);
            rows.extend(
                clones
                    .iter()
                    .filter(|c| {
                        matcher.matches(&clone_item(c, summaries, &self.ignored_repos))
                            && self.matches_clone(c, cx.tags, tag_query)
                    })
                    .map(RepositoryRow::Clone),
            );
        }

        rows.extend(
            self.remote_repos(catalog, clones)
                .filter(|repo| {
                    matcher.matches(&remote_list::repo_item(repo))
                        && self.source.matches(&repo.sources)
                        && tag_query.is_none_or(|q| q.matches(&cx.repo_tags.tags_of(repo.id)))
                })
                .map(RepositoryRow::Remote),
        );

        let columns = self.repository_columns();
        let list = if ignored {
            &mut self.ignored
        } else {
            &mut self.repositories
        };
        if !columns.contains(&list.sort) {
            list.sort = SortKey::Name;
            list.descending = false;
        }
        sort_rows(
            &mut rows,
            list.sort,
            list.descending,
            (cx.tags, cx.repo_tags),
        );
        let order: Vec<_> = rows.iter().map(|r| r.id()).collect();
        self.panel.update(&mut list.selection, &order);
        self.repository_panel(ui, (&rows, &order), (cx, clones), panel_cx, action);

        if !ignored {
            self.repository_status(ui, result, catalog, cx.has_clone_root, action);
        }

        if rows.is_empty() {
            ui.weak(if ignored {
                if catalog.is_some_and(|c| c.ignored.is_empty()) {
                    "Nothing ignored."
                } else {
                    "Nothing matches the filter."
                }
            } else if !self.show_remote && !show_local {
                "Enable remote repositories or local clones to show them here."
            } else if !self.show_remote && scan.is_some() && clones.is_empty() {
                "No clones in the clone root yet."
            } else {
                "Nothing matches the filter."
            });
            return;
        }

        // Labels must leave clicks to their table row.
        ui.style_mut().interaction.selectable_labels = false;
        egui::ScrollArea::horizontal()
            .id_salt(("repositories_scroll", ignored))
            .auto_shrink(false)
            .show(ui, |ui| {
                self.repositories_table(ui, (&rows, &order), &columns, cx)
            });
    }

    fn repository_status(
        &self,
        ui: &mut egui::Ui,
        result: Option<&Result<ScanResult, String>>,
        catalog: Option<&Catalog>,
        has_clone_root: bool,
        action: &mut Option<ReposAction>,
    ) {
        if self.show_remote {
            if let Some(catalog) = catalog {
                remote_list::manual_owners(ui, &catalog.manual_owners, action);
                if catalog.last_sync.is_none() && catalog.relevant == 0 {
                    ui.weak("Sync with GitHub to list remote repositories.");
                }
            } else {
                ui.weak("Loading remote repositories…");
            }
        }
        if self.show_local {
            match result {
                Some(Err(error)) => {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                None if self.scanning.is_some() => {
                    ui.weak("Scanning the clone root…");
                }
                None if has_clone_root => {
                    ui.weak("Local clones haven't been scanned yet.");
                }
                _ => {}
            }
            if !has_clone_root {
                ui.horizontal(|ui| {
                    ui.weak("Set a clone root to list local clones.");
                    if ui.button("Open Settings").clicked() {
                        *action = Some(ReposAction::OpenSettings);
                    }
                });
            }
        }
    }

    fn remote_repos<'a>(
        &self,
        catalog: Option<&'a Catalog>,
        clones: &[CloneInfo],
    ) -> impl Iterator<Item = &'a RepoRow> + use<'a> {
        let mut rows: &[RepoRow] = &[];
        let mut extra: &[RepoRow] = &[];
        let mut cloned = HashSet::new();
        if let Some(catalog) = catalog {
            match self.view {
                View::Ignored => rows = &catalog.ignored,
                View::All if self.show_remote => {
                    rows = &catalog.inbox;
                    if !self.filter.hide_ignored {
                        extra = &catalog.ignored_remote;
                    }
                    // A scan and catalog refresh can arrive in separate messages.
                    cloned.extend(clones.iter().filter_map(|c| c.repo_id));
                }
                _ => {}
            }
        }
        rows.iter()
            .chain(extra)
            .filter(move |r| !cloned.contains(&r.id))
    }

    fn matches_clone(&self, clone: &CloneInfo, tags: &TagIndex, tag_query: Option<&Query>) -> bool {
        self.show.matches(clone)
            && branch_matches(
                &self.branch,
                clone.status.as_ref().ok().and_then(|s| s.branch.as_deref()),
            )
            && tag_query.is_none_or(|q| q.matches(&tags.tags_of(clone.id)))
    }

    fn repository_panel(
        &mut self,
        ui: &mut egui::Ui,
        (rows, order): (&[RepositoryRow<'_>], &[RowId]),
        (cx, clones): (&ReposContext<'_>, &[CloneInfo]),
        panel_cx: &PanelContext<'_>,
        action: &mut Option<ReposAction>,
    ) {
        let ignored = self.view == View::Ignored;
        let selection = if ignored {
            &mut self.ignored.selection
        } else {
            &mut self.repositories.selection
        };
        let mut clone_ids = Vec::new();
        let mut repos = Vec::new();
        let mut single = None;
        for row in rows
            .iter()
            .copied()
            .filter(|r| selection.contains(r.id()))
            .take(selection.len())
        {
            single = Some(row);
            match row {
                RepositoryRow::Clone(clone) => clone_ids.push(clone.id),
                RepositoryRow::Remote(repo) => repos.push(repo),
            }
        }
        let repo_ids = repos.iter().map(|r| r.id).collect();
        let mut remote_action = None;
        let mut extras = Extras::default();
        let targets = if ignored {
            Targets::repos(repo_ids, clones)
        } else {
            Targets::mixed(clone_ids, repo_ids)
        };
        if selection.len() == 1
            && let Some(single) = single
        {
            match single {
                RepositoryRow::Clone(clone) => {
                    extras = clone_panel_extras(clone, cx);
                }
                RepositoryRow::Remote(repo) => {
                    extras.tags = Some(Box::new(|ui, action| {
                        selected_tags(
                            ui,
                            RuleTarget::Repo(repo.id),
                            cx.repo_tags,
                            cx.rules,
                            action,
                        );
                    }));
                    if !ignored {
                        extras.details = Some(Box::new(|ui, _| remote_details(ui, repo)));
                    }
                }
            }
        }
        if ignored || !repos.is_empty() {
            extras.buttons = Some(Box::new(|ui, _| {
                remote_action = remote_actions(ui, &repos, (!ignored).then_some(&self.cloning));
            }));
        }
        self.panel
            .show(ui, (selection, order), &targets, panel_cx, extras, action);
        if let Some(remote_action) = remote_action {
            if let ReposAction::Clone(ids) | ReposAction::SetIgnored { repo_ids: ids, .. } =
                &remote_action
            {
                let acted_on: HashSet<_> = ids.iter().copied().map(RowId::Remote).collect();
                selection.retain_where(|id| !acted_on.contains(id));
            }
            *action = Some(remote_action);
        }
    }

    fn repository_columns(&self) -> Vec<SortKey> {
        use SortKey::*;
        if self.view == View::Ignored || !self.show_local {
            return vec![
                Name,
                Tags,
                Remote(RepoColumn::Sources),
                Remote(RepoColumn::Language),
                Remote(RepoColumn::Stars),
                Remote(RepoColumn::Pushed),
                Remote(RepoColumn::Description),
            ];
        }
        let mut columns = vec![Name, Tags, Folder, Branch, Changes, Sync];
        if self.show_remote {
            columns.extend([
                Remote(RepoColumn::Sources),
                Remote(RepoColumn::Language),
                Remote(RepoColumn::Stars),
                Remote(RepoColumn::Pushed),
                Remote(RepoColumn::Description),
            ]);
        }
        columns.extend([Stash, Problems]);
        columns
    }

    fn repositories_table(
        &mut self,
        ui: &mut egui::Ui,
        (rows, order): (&[RepositoryRow<'_>], &[RowId]),
        columns: &[SortKey],
        cx: &ReposContext<'_>,
    ) {
        let ignored_view = self.view == View::Ignored;
        let list = if ignored_view {
            &mut self.ignored
        } else {
            &mut self.repositories
        };
        let mark_ignored = !ignored_view && !self.filter.hide_ignored;
        let show_remote_badge = !ignored_view && self.show_local;
        let row_height = ui.text_style_height(&egui::TextStyle::Body) + 8.0;
        let mut table = TableBuilder::new(ui)
            .id_salt((
                "repositories",
                ignored_view,
                !ignored_view && self.show_local,
                !ignored_view && self.show_remote,
            ))
            .striped(true)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
        for key in columns {
            table = table.column(key.column());
        }
        table
            .header(24.0, |mut header| {
                for &key in columns {
                    header.col(|ui| {
                        if matches!(key, SortKey::Stash | SortKey::Problems) {
                            ui.strong(key.title());
                        } else {
                            let starts_descending =
                                matches!(key, SortKey::Remote(k) if k.starts_descending());
                            sort_header(
                                ui,
                                key.title(),
                                key,
                                &mut list.sort,
                                &mut list.descending,
                                starts_descending,
                            );
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(row_height, rows.len(), |mut row| {
                    let repo = rows[row.index()];
                    row.set_selected(list.selection.contains(repo.id()));
                    for &key in columns {
                        row.col(|ui| match (repo, key) {
                            (RepositoryRow::Clone(clone), SortKey::Name) => {
                                let ignored = clone
                                    .repo_id
                                    .is_some_and(|id| self.ignored_repos.contains(&id));
                                name_cell(ui, clone, mark_ignored && ignored);
                            }
                            (RepositoryRow::Remote(repo), SortKey::Name) => {
                                let cloning = !ignored_view && self.cloning.contains(&repo.id);
                                remote_list::name_cell(ui, repo, cloning, mark_ignored);
                                if show_remote_badge {
                                    ui.weak("remote");
                                }
                            }
                            _ => repository_cell(ui, repo, key, (cx.tags, cx.repo_tags)),
                        });
                    }
                    list.selection.handle(&row.response(), order, row.index());
                });
            });
    }

    fn problems_view(
        &mut self,
        ui: &mut egui::Ui,
        (scan, summaries): (&ScanResult, Option<&HashMap<i64, RepoSummary>>),
        cx: &ReposContext<'_>,
        panel_cx: &PanelContext<'_>,
        action: &mut Option<ReposAction>,
    ) {
        if scan.problem_count() == 0 {
            ui.add_space(8.0);
            ui.weak("No problems found.");
            return;
        }
        let matcher = self.filter.matcher(true);
        let show = self.problem_show;
        // Missing folders and stray folders have no repo to describe them: they match by name
        // and folder alone, and only while no language is picked.
        let bare = |full_name: Option<&str>, path: &str| {
            let folder = path.rsplit('/').next().unwrap_or(path);
            let (owner, name) = match full_name.and_then(|n| n.split_once('/')) {
                Some((owner, name)) => (Some(owner), name),
                None => (None, layout::split_suffix(folder).0),
            };
            matcher.matches(&Item {
                owner,
                name,
                folder: Some(folder),
                ..Item::default()
            })
        };
        let missing: Vec<_> = scan
            .missing
            .iter()
            .filter(|m| show.shows(ProblemShow::Missing) && bare(m.name.as_deref(), &m.path))
            .collect();
        let sections: Vec<(ProblemKind, Vec<(&CloneInfo, &Problem)>)> = ProblemKind::ALL
            .into_iter()
            .filter(|kind| show.shows(ProblemShow::Kind(*kind)))
            .map(|kind| {
                let entries = scan
                    .clones
                    .iter()
                    .filter(|c| matcher.matches(&clone_item(c, summaries, &self.ignored_repos)))
                    .flat_map(|c| {
                        c.problems
                            .iter()
                            .filter(|p| ProblemKind::of(p) == kind)
                            .map(move |p| (c, p))
                    })
                    .collect();
                (kind, entries)
            })
            .collect();
        let strays: Vec<&String> = scan
            .strays
            .iter()
            .filter(|s| show.shows(ProblemShow::Strays) && bare(None, s))
            .collect();

        // Rows of clones can be selected; a clone with two problems is listed (and selected)
        // twice. Missing folders and stray folders aren't clones, so they can't be.
        let order: Vec<i64> = sections
            .iter()
            .flat_map(|(_, entries)| entries.iter().map(|(c, _)| c.id))
            .collect();
        self.panel.update(&mut self.problems_selection, &order);
        let targets = Targets::clones(self.problems_selection.in_order(&order));
        let extras = self
            .problems_selection
            .single()
            .and_then(|id| scan.clones.iter().find(|clone| clone.id == id))
            .map_or_else(Extras::default, |clone| clone_panel_extras(clone, cx));
        self.panel.show(
            ui,
            (&self.problems_selection, &order),
            &targets,
            panel_cx,
            extras,
            action,
        );

        let listed =
            missing.len() + strays.len() + sections.iter().map(|(_, e)| e.len()).sum::<usize>();
        ui.style_mut().interaction.selectable_labels = false;
        // Keep every table and its scrollbar inside the list pane.
        ui.shrink_clip_rect(ui.available_rect_before_wrap());
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                problem_section(ui, "Missing folders", MISSING_HELP, missing.len(), |ui| {
                    problem_table(
                        ui,
                        &[
                            ("Repository", 85.0),
                            ("Folder", 65.0),
                            ("Missing since (UTC)", 140.0),
                        ],
                        65.0,
                        missing.len(),
                        egui::Sense::hover(),
                        |mut row| {
                            let gone = missing[row.index()];
                            row.col(|ui| {
                                ui.label(gone.name.as_deref().unwrap_or("—"));
                            });
                            row.col(|ui| {
                                ui.label(&gone.path);
                            });
                            row.col(|ui| {
                                ui.label(&gone.since);
                            });
                            row.col(|ui| {
                                if ui
                                    .small_button("Forget")
                                    .on_hover_text(
                                        "Removes it from the database, along with its tags",
                                    )
                                    .clicked()
                                {
                                    *action = Some(ReposAction::ForgetClone(gone.id));
                                }
                            });
                        },
                    );
                });

                let mut offset = 0;
                for (kind, entries) in sections {
                    problem_section(ui, kind.title(), kind.help(), entries.len(), |ui| {
                        if kind == ProblemKind::OutOfLayout
                            && entries.len() > 1
                            && ui
                                .add_enabled(
                                    !self.layout_move_pending,
                                    egui::Button::new(format!(
                                        "Move all {} into place",
                                        entries.len()
                                    )),
                                )
                                .clicked()
                        {
                            *action = Some(ReposAction::MoveIntoPlace(
                                entries
                                    .iter()
                                    .filter_map(|(clone, problem)| {
                                        if let Problem::OutOfLayout { expected } = problem {
                                            Some(layout_move(clone, expected))
                                        } else {
                                            None
                                        }
                                    })
                                    .collect(),
                            ));
                        }
                        self.clone_problems_table(
                            ui,
                            kind,
                            &entries,
                            (&order, offset),
                            cx.upstream_name,
                            action,
                        );
                    });
                    offset += entries.len();
                }

                problem_section(ui, "Not git repos", STRAYS_HELP, strays.len(), |ui| {
                    problem_table(
                        ui,
                        &[("Folder", 65.0)],
                        160.0,
                        strays.len(),
                        egui::Sense::hover(),
                        |mut row| {
                            let stray = strays[row.index()];
                            row.col(|ui| {
                                ui.label(stray);
                            });
                            row.col(|ui| {
                                if ui
                                    .small_button("Look for repos inside")
                                    .on_hover_text("Find repositories in this folder")
                                    .clicked()
                                {
                                    *action = Some(ReposAction::PreviewImport {
                                        folder: Some(scan.root.join(stray)),
                                        paths: Vec::new(),
                                    });
                                }
                            });
                        },
                    );
                });
                if listed == 0 {
                    ui.add_space(8.0);
                    ui.weak("Nothing matches the filter.");
                }
            });
    }

    fn clone_problems_table(
        &mut self,
        ui: &mut egui::Ui,
        kind: ProblemKind,
        entries: &[(&CloneInfo, &Problem)],
        (order, offset): (&[i64], usize),
        upstream_name: &str,
        action: &mut Option<ReposAction>,
    ) {
        let field = kind.field();
        let mut columns = vec![("Repository", 85.0), ("Folder", 65.0)];
        columns.extend(field);

        let ctx = ui.ctx().clone();
        problem_table(
            ui,
            &columns,
            kind.actions_width(),
            entries.len(),
            egui::Sense::click(),
            |mut row| {
                let (clone, problem) = entries[row.index()];
                row.set_selected(self.problems_selection.contains(clone.id));
                row.col(|ui| {
                    ui.label(clone.display_name());
                });
                row.col(|ui| {
                    ui.label(&clone.rel_path);
                });
                if field.is_some() {
                    row.col(|ui| problem_field(ui, clone, problem));
                }
                let mut show_details = false;
                row.col(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        show_details = ui
                            .small_button("Details")
                            .on_hover_text("Show clone details in the selection panel")
                            .clicked();
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(
                                !matches!(
                                    kind,
                                    ProblemKind::OutOfLayout | ProblemKind::UnqualifiedFolder
                                ) || !self.layout_move_pending,
                                |ui| problem_action(ui, clone, problem, upstream_name, action),
                            );
                        });
                    });
                });
                let response = row.response();
                self.problems_selection
                    .handle(&response, order, offset + row.index());
                if show_details {
                    self.problems_selection.select_only(clone.id);
                    self.panel.open = true;
                }
                if show_details || response.clicked() {
                    ctx.request_repaint();
                }
            },
        );
    }
}

/// A labelled drop-down that picks one of `options`.
fn combo<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    (label, id): (&str, &str),
    value: &mut T,
    options: impl IntoIterator<Item = (T, &'static str)>,
) {
    let options: Vec<(T, &str)> = options.into_iter().collect();
    let selected = options
        .iter()
        .find(|(option, _)| option == value)
        .map_or("", |(_, text)| text);
    keep_together(ui, 200.0);
    let label = ui.label(label);
    egui::ComboBox::from_id_salt(id)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for (option, text) in options {
                ui.selectable_value(value, option, text);
            }
        })
        .response
        .labelled_by(label.id);
}

/// `spec` is comma-separated parts of branch names: a branch matches if it has any of them
/// and none of the ones starting with `!`. A detached HEAD has no branch name.
fn branch_matches(spec: &str, branch: Option<&str>) -> bool {
    let branch = branch.unwrap_or("").to_lowercase();
    let mut wanted = false;
    let mut found = false;
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match part.strip_prefix('!').map(str::trim) {
            Some("") => {}
            Some(unwanted) => {
                if branch.contains(&unwanted.to_lowercase()) {
                    return false;
                }
            }
            None => {
                wanted = true;
                found |= branch.contains(&part.to_lowercase());
            }
        }
    }
    !wanted || found
}

/// What the shared filter sees of a clone: its repo's owner and name (or its folder), and what
/// the last sync said about that repo.
fn clone_item<'a>(
    clone: &'a CloneInfo,
    summaries: Option<&'a HashMap<i64, RepoSummary>>,
    ignored: &HashSet<i64>,
) -> Item<'a> {
    let summary = clone
        .repo_id
        .and_then(|id| summaries.and_then(|s| s.get(&id)));
    let url = clone.repo();
    Item {
        owner: url.map(|u| u.owner.as_str()),
        name: url.map_or_else(
            || layout::split_suffix(clone.folder_name()).0,
            |u| u.name.as_str(),
        ),
        folder: Some(clone.folder_name()),
        description: summary.and_then(|s| s.description.as_deref()),
        language: summary.and_then(|s| s.language.as_deref()),
        ignored: clone.repo_id.is_some_and(|id| ignored.contains(&id)),
        archived: summary.is_some_and(|s| s.is_archived),
    }
}

fn no_clone_root(ui: &mut egui::Ui, action: &mut Option<ReposAction>) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.3);
        ui.heading("No clone root yet");
        ui.weak("Pick the folder that holds (or will hold) your clones.");
        ui.add_space(6.0);
        if ui.button("Open Settings").clicked() {
            *action = Some(ReposAction::OpenSettings);
        }
    });
}

fn scan_result(result: Option<&Result<ScanResult, String>>) -> Option<&ScanResult> {
    result.and_then(|r| r.as_ref().ok())
}

fn repository_count(catalog: Option<&Catalog>, scan: Option<&ScanResult>) -> usize {
    let clones = scan.map_or(&[][..], |s| &s.clones);
    let known: HashSet<_> = clones
        .iter()
        .filter_map(|c| c.repo_id)
        .chain(
            catalog
                .into_iter()
                .flat_map(|c| c.inbox.iter().map(|r| r.id)),
        )
        .collect();
    known.len() + clones.iter().filter(|c| c.repo_id.is_none()).count()
}

fn repository_cell(
    ui: &mut egui::Ui,
    row: RepositoryRow<'_>,
    key: SortKey,
    (clone_tags, repo_tags): (&TagIndex, &TagIndex),
) {
    match (row, key) {
        (RepositoryRow::Clone(clone), SortKey::Folder) => {
            ui.weak(&clone.rel_path);
        }
        (RepositoryRow::Clone(clone), SortKey::Branch) => branch_cell(ui, clone),
        (RepositoryRow::Clone(clone), SortKey::Changes) => changes_cell(ui, clone),
        (RepositoryRow::Clone(clone), SortKey::Sync) => sync_cell(ui, clone),
        (RepositoryRow::Clone(clone), SortKey::Stash) => stash_cell(ui, clone),
        (RepositoryRow::Clone(clone), SortKey::Problems) => problems_cell(ui, clone),
        (RepositoryRow::Remote(repo), SortKey::Remote(key)) => key.cell(ui, repo),
        (row, SortKey::Tags) => {
            let tagging = match row {
                RepositoryRow::Clone(clone) => clone_tags.by_clone.get(&clone.id),
                RepositoryRow::Remote(repo) => repo_tags.by_clone.get(&repo.id),
            };
            if let Some(tagging) = tagging {
                tag_summary(ui, tagging);
            }
        }
        _ => {}
    }
}

fn sort_rows(
    rows: &mut [RepositoryRow<'_>],
    key: SortKey,
    descending: bool,
    (clone_tags, repo_tags): (&TagIndex, &TagIndex),
) {
    // Compute the name and tag keys once per row.
    let mut keyed: Vec<_> = rows
        .iter()
        .copied()
        .map(|row| {
            let name = row.name().to_lowercase();
            let tags = (key == SortKey::Tags)
                .then(|| {
                    let tags = match row {
                        RepositoryRow::Clone(clone) => clone_tags.tags_of(clone.id),
                        RepositoryRow::Remote(repo) => repo_tags.tags_of(repo.id),
                    };
                    tags.into_iter().collect::<Vec<_>>().join(" ")
                })
                .filter(|tags| !tags.is_empty());
            (row, name, tags)
        })
        .collect();
    keyed.sort_by(|(a, a_name, a_tags), (b, b_name, b_tags)| {
        let by_name = || a_name.cmp(b_name);
        let order = match key {
            SortKey::Name => {
                let name = by_name();
                if descending { name.reverse() } else { name }
            }
            SortKey::Tags => present_first(a_tags.as_ref(), b_tags.as_ref(), descending, Ord::cmp),
            SortKey::Remote(key) => match (a, b) {
                (RepositoryRow::Remote(a), RepositoryRow::Remote(b)) => {
                    key.compare(a, b, descending)
                }
                (RepositoryRow::Remote(_), RepositoryRow::Clone(_)) => Ordering::Less,
                (RepositoryRow::Clone(_), RepositoryRow::Remote(_)) => Ordering::Greater,
                _ => Ordering::Equal,
            },
            _ => match (a, b) {
                (RepositoryRow::Clone(a), RepositoryRow::Clone(b)) => {
                    let order = compare_clones(a, b, key).then_with(|| a.rel_path.cmp(&b.rel_path));
                    if descending { order.reverse() } else { order }
                }
                (RepositoryRow::Clone(_), RepositoryRow::Remote(_)) => Ordering::Less,
                (RepositoryRow::Remote(_), RepositoryRow::Clone(_)) => Ordering::Greater,
                _ => Ordering::Equal,
            },
        };
        order.then_with(by_name).then_with(|| match (a, b) {
            (RepositoryRow::Clone(a), RepositoryRow::Clone(b)) => a.rel_path.cmp(&b.rel_path),
            _ => Ordering::Equal,
        })
    });
    for (row, (sorted, _, _)) in rows.iter_mut().zip(keyed) {
        *row = sorted;
    }
}

fn compare_clones(a: &CloneInfo, b: &CloneInfo, key: SortKey) -> Ordering {
    fn branch(c: &CloneInfo) -> Option<&str> {
        c.status.as_ref().ok().and_then(|s| s.branch.as_deref())
    }
    let changes = |c: &CloneInfo| c.status.as_ref().map_or(0, Status::total_changes);
    let sync = |c: &CloneInfo| {
        c.status.as_ref().map_or(0, |s| match s.ahead_behind {
            Some((ahead, behind)) => ahead + behind,
            None if s.upstream_gone() => u32::MAX,
            None => 0,
        })
    };
    match key {
        SortKey::Folder => a.rel_path.cmp(&b.rel_path),
        SortKey::Branch => branch(a).cmp(&branch(b)),
        SortKey::Changes => changes(a).cmp(&changes(b)),
        SortKey::Sync => sync(a).cmp(&sync(b)),
        _ => Ordering::Equal,
    }
}

fn remote_actions(
    ui: &mut egui::Ui,
    repos: &[&RepoRow],
    cloning: Option<&HashSet<i64>>,
) -> Option<ReposAction> {
    if let Some(cloning) = cloning {
        let clonable = repos
            .iter()
            .filter(|r| !cloning.contains(&r.id))
            .map(|r| r.id);
        if ui
            .add_enabled(
                clonable.clone().next().is_some(),
                egui::Button::new("Clone"),
            )
            .on_hover_text("Clone the selected remote repositories into the clone root")
            .clicked()
        {
            return Some(ReposAction::Clone(clonable.collect()));
        }
    }

    for (label, ignored) in [("Ignore", true), ("Un-ignore", false)] {
        let ids = repos.iter().filter(|r| r.ignored != ignored).map(|r| r.id);
        let any = ids.clone().next().is_some();
        if (any || (cloning.is_none() && !ignored))
            && ui.add_enabled(any, egui::Button::new(label)).clicked()
        {
            return Some(ReposAction::SetIgnored {
                repo_ids: ids.collect(),
                ignored,
            });
        }
    }
    None
}

fn remote_details(ui: &mut egui::Ui, repo: &RepoRow) {
    let name = repo.full_name();
    ui.heading(&name);
    ui.hyperlink_to("View on GitHub", format!("https://github.com/{name}"));
    if let Some(description) = &repo.description {
        ui.label(description);
    }
    for key in [
        RepoColumn::Sources,
        RepoColumn::Language,
        RepoColumn::Stars,
        RepoColumn::Pushed,
    ] {
        ui.horizontal(|ui| {
            ui.strong(key.title());
            key.cell(ui, repo);
        });
    }
}

/// `ignored`: the clone's repo is ignored, and that's worth saying here.
fn name_cell(ui: &mut egui::Ui, clone: &CloneInfo, ignored: bool) {
    ui.label(clone.display_name());
    if let Some(repo) = clone.repo()
        && !repo.is_github()
    {
        ui.weak(&repo.host);
    }
    if ignored {
        ui.weak("ignored")
            .on_hover_text("Its repo is in the Ignored list.");
    }
}

fn branch_cell(ui: &mut egui::Ui, clone: &CloneInfo) {
    match &clone.status {
        Err(error) => {
            ui.colored_label(ui.visuals().error_fg_color, "git error")
                .on_hover_text(error);
        }
        Ok(status) => {
            match &status.branch {
                Some(branch) => ui.label(branch),
                None => ui.weak("(detached)"),
            };
            if status.head.is_none() {
                ui.weak("no commits");
            }
        }
    }
}

fn changes_cell(ui: &mut egui::Ui, clone: &CloneInfo) {
    let Ok(status) = &clone.status else { return };
    let total = status.total_changes();
    if total == 0 {
        ui.weak("—");
        return;
    }
    let color = if status.conflicts > 0 {
        ui.visuals().error_fg_color
    } else {
        ui.visuals().warn_fg_color
    };
    ui.colored_label(color, total.to_string())
        .on_hover_text(describe_changes(status));
}

fn sync_cell(ui: &mut egui::Ui, clone: &CloneInfo) {
    let Ok(status) = &clone.status else { return };
    match (status.ahead_behind, &status.upstream) {
        (Some((0, 0)), upstream) => {
            ui.weak("✔").on_hover_text(format!(
                "In sync with {}, as of the last fetch",
                upstream.as_deref().unwrap_or("its upstream")
            ));
        }
        (Some((ahead, behind)), upstream) => {
            ui.colored_label(ui.visuals().warn_fg_color, ahead_behind_text(ahead, behind))
                .on_hover_text(format!(
                    "{ahead} ahead, {behind} behind {}, as of the last fetch",
                    upstream.as_deref().unwrap_or("its upstream")
                ));
        }
        (None, Some(upstream)) => {
            ui.colored_label(ui.visuals().warn_fg_color, "gone")
                .on_hover_text(format!("The upstream branch {upstream} no longer exists"));
        }
        (None, None) => {
            ui.weak("—").on_hover_text("No upstream branch");
        }
    }
}

fn stash_cell(ui: &mut egui::Ui, clone: &CloneInfo) {
    if let Ok(status) = &clone.status
        && status.stashes > 0
    {
        ui.label(status.stashes.to_string()).on_hover_text(plural(
            status.stashes,
            "stash",
            "stashes",
        ));
    }
}

fn problems_cell(ui: &mut egui::Ui, clone: &CloneInfo) {
    if clone.problems.is_empty() {
        return;
    }
    let short: Vec<String> = clone.problems.iter().map(short_problem).collect();
    let long: Vec<String> = clone.problems.iter().map(describe_problem).collect();
    let informational = clone
        .problems
        .iter()
        .all(|p| matches!(p, Problem::OtherHost { .. } | Problem::NotListed));
    let response = if informational {
        ui.weak(short.join(", "))
    } else {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!("⚠ {}", short.join(", ")),
        )
    };
    response.on_hover_text(long.join("\n"));
}

fn clone_panel_extras<'a>(clone: &'a CloneInfo, cx: &ReposContext<'a>) -> Extras<'a> {
    let (tags, rules) = (cx.tags, cx.rules);
    Extras {
        tags: Some(Box::new(move |ui, action| {
            selected_tags(ui, RuleTarget::Clone(clone.id), tags, rules, action);
        })),
        details: Some(Box::new(|ui, action| details(ui, clone, action))),
        ..Extras::default()
    }
}

/// Tags of the selected row, with removal for manual tags and exceptions for rule tags.
fn selected_tags(
    ui: &mut egui::Ui,
    target: RuleTarget,
    index: &TagIndex,
    rules: &[Rule],
    action: &mut Option<ReposAction>,
) {
    let (id, exception_help) = match target {
        RuleTarget::Clone(id) => (id, "Skip this rule for this clone"),
        RuleTarget::Repo(id) => (id, "Skip this rule for this repository and its clones"),
    };
    let Some(tagging) = index
        .by_clone
        .get(&id)
        .filter(|tagging| !tagging.is_empty())
    else {
        ui.weak("None yet");
        return;
    };
    ui.horizontal_wrapped(|ui| {
        for tag in &tagging.manual {
            if ui
                .add(egui::Button::new(format!("{tag} ×")).small())
                .on_hover_text("Manual tag. Click to remove it.")
                .clicked()
            {
                let (clone_ids, repo_ids) = match target {
                    RuleTarget::Clone(id) => (vec![id], Vec::new()),
                    RuleTarget::Repo(id) => (Vec::new(), vec![id]),
                };
                *action = Some(ReposAction::Tags(TagsAction::RemoveTag {
                    clone_ids,
                    repo_ids,
                    tag: tag.clone(),
                }));
            }
        }
    });
    for (tag, rule_ids) in &tagging.auto {
        ui.horizontal(|ui| {
            let from: Vec<String> = rule_ids
                .iter()
                .filter_map(|id| rules.iter().find(|r| r.id == *id))
                .map(Rule::describe)
                .collect();
            ui.label(egui::RichText::new(tag).italics())
                .on_hover_text(format!("Added by a rule:\n{}", from.join("\n")));
            if tagging.manual.contains(tag) {
                ui.weak("(also manual)");
            }
            // One action per frame: except the first rule; any others show up next.
            if let Some(&rule_id) = rule_ids.first()
                && ui
                    .small_button("Add exception")
                    .on_hover_text(exception_help)
                    .clicked()
            {
                *action = Some(ReposAction::Tags(TagsAction::SetRuleException {
                    rule_id,
                    target,
                    excepted: true,
                }));
            }
        });
    }
}

/// The one clone selected: where it is, its remotes, status and problems.
fn details(ui: &mut egui::Ui, clone: &CloneInfo, action: &mut Option<ReposAction>) {
    ui.heading(clone.display_name());
    ui.weak(clone.abs_path.display().to_string());
    ui.add_space(6.0);
    ui.strong("Remotes");
    if clone.remotes.is_empty() {
        ui.weak("None");
    } else {
        let main_index = match clone.main {
            MainRemote::Chosen { index, .. } => Some(index),
            _ => None,
        };
        egui::Grid::new(("remotes", clone.id))
            .num_columns(2)
            .spacing([12.0, 4.0])
            .show(ui, |ui| {
                for (index, remote) in clone.remotes.iter().enumerate() {
                    if Some(index) == main_index {
                        ui.strong(&remote.name).on_hover_text("Main remote");
                    } else {
                        ui.label(&remote.name);
                    }
                    ui.vertical(|ui| {
                        ui.label(&remote.url);
                        match &remote.parsed {
                            Some(repo) => ui.weak(format!("{} · {}", repo.host, repo.full_name())),
                            None => ui.weak("Not a hosted repo URL"),
                        };
                    });
                    ui.end_row();
                }
            });
        if clone.remotes.len() > 1 {
            ui.add_space(4.0);
            main_remote_picker(ui, clone, action);
        }
    }

    ui.add_space(10.0);
    ui.strong("Status");
    match &clone.status {
        Err(error) => {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        Ok(status) => {
            egui::Grid::new(("status", clone.id))
                .num_columns(2)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    ui.label("Branch");
                    ui.label(status.branch.as_deref().unwrap_or("(detached HEAD)"));
                    ui.end_row();

                    ui.label("Commit");
                    ui.label(match &status.head {
                        Some(head) => head.chars().take(12).collect(),
                        None => "no commits yet".to_owned(),
                    });
                    ui.end_row();

                    ui.label("Upstream");
                    ui.label(match (&status.upstream, status.ahead_behind) {
                        (None, _) => "none".to_owned(),
                        (Some(up), None) => format!("{up} (gone)"),
                        (Some(up), Some((0, 0))) => format!("{up}, in sync"),
                        (Some(up), Some((a, b))) => format!("{up}, {a} ahead, {b} behind"),
                    });
                    ui.end_row();

                    ui.label("Changes");
                    ui.label(describe_changes(status));
                    ui.end_row();

                    ui.label("Stashes");
                    ui.label(status.stashes.to_string());
                    ui.end_row();
                });
            ui.weak("Ahead/behind counts are as of the last fetch.");
        }
    }

    ui.add_space(10.0);
    ui.strong("Problems");
    if clone.problems.is_empty() {
        ui.weak("None");
    }
    for problem in &clone.problems {
        ui.label(format!("• {}", describe_problem(problem)));
    }
}

fn main_remote_picker(ui: &mut egui::Ui, clone: &CloneInfo, action: &mut Option<ReposAction>) {
    let (current, picked_by_hand) = match clone.main {
        MainRemote::Chosen {
            index,
            picked_by_hand,
        } => (clone.remotes[index].name.clone(), picked_by_hand),
        _ => ("Choose…".to_owned(), false),
    };
    ui.horizontal(|ui| {
        let label = ui.label("Main remote");
        egui::ComboBox::from_id_salt(("main_remote", clone.id))
            .selected_text(if picked_by_hand {
                format!("{current} (picked)")
            } else {
                current.clone()
            })
            .show_ui(ui, |ui| {
                for remote in &clone.remotes {
                    let selected = matches!(clone.main, MainRemote::Chosen { index, .. }
                        if clone.remotes[index].name == remote.name);
                    if ui
                        .selectable_label(selected, &remote.name)
                        .on_hover_text(&remote.url)
                        .clicked()
                    {
                        *action = Some(ReposAction::SetMainRemote {
                            clone_id: clone.id,
                            remote: Some(remote.name.clone()),
                        });
                    }
                }
                if picked_by_hand
                    && ui
                        .selectable_label(false, "Automatic")
                        .on_hover_text("Default remote name, then origin, then the only remote")
                        .clicked()
                {
                    *action = Some(ReposAction::SetMainRemote {
                        clone_id: clone.id,
                        remote: None,
                    });
                }
            })
            .response
            .labelled_by(label.id);
    });
}

fn problem_section(
    ui: &mut egui::Ui,
    title: &str,
    help: &str,
    count: usize,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    if count == 0 {
        return;
    }
    ui.heading(egui::RichText::new(format!("{title} ({count})")).strong());
    ui.weak(help);
    ui.add_space(4.0);
    ui.push_id(title, add_contents);
    ui.add_space(12.0);
}

fn problem_table(
    ui: &mut egui::Ui,
    columns: &[(&str, f32)],
    actions_width: f32,
    count: usize,
    sense: egui::Sense,
    add_row: impl FnMut(TableRow<'_, '_>),
) {
    let row_height = ui.spacing().interact_size.y + 2.0;
    egui::ScrollArea::horizontal()
        .id_salt("table_scroll")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
            let mut table = TableBuilder::new(ui)
                .id_salt("table")
                .vscroll(false)
                .striped(true)
                .sense(sense)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
            for &(_, min_width) in columns {
                table = table.column(Column::remainder().at_least(min_width).clip(true));
            }
            table
                .column(Column::exact(actions_width))
                .header(row_height, |mut header| {
                    for &(title, _) in columns {
                        header.col(|ui| {
                            ui.strong(title);
                        });
                    }
                    header.col(|ui| {
                        ui.strong("Actions");
                    });
                })
                .body(|body| body.rows(row_height, count, add_row));
        });
}

fn problem_field(ui: &mut egui::Ui, clone: &CloneInfo, problem: &Problem) {
    match problem {
        Problem::NoMainRemote => {
            let names: Vec<_> = clone
                .remotes
                .iter()
                .map(|remote| remote.name.as_str())
                .collect();
            ui.label(names.join(", "));
        }
        Problem::Renamed { name, .. } | Problem::MissingUpstream { name, .. } => {
            ui.label(name);
        }
        Problem::NotHosted { url } => {
            ui.label(url);
        }
        Problem::OtherHost { host } => {
            ui.label(host);
        }
        Problem::OutOfLayout { expected } | Problem::UnqualifiedFolder { expected } => {
            ui.label(expected);
        }
        Problem::GitError { message } => {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
        Problem::NotListed | Problem::NotOnGitHub | Problem::NoRemotes => {}
    }
}

fn problem_action(
    ui: &mut egui::Ui,
    clone: &CloneInfo,
    problem: &Problem,
    upstream_name: &str,
    action: &mut Option<ReposAction>,
) {
    match problem {
        Problem::NotListed => {
            if let Some(repo) = clone.repo()
                && ui
                    .small_button("Add by hand")
                    .on_hover_text("List it from now on, as if a source did")
                    .clicked()
            {
                *action = Some(ReposAction::AddManual(repo.full_name()));
            }
        }
        Problem::Renamed { url, .. } => {
            if let Some(remote) = clone.main_remote()
                && ui
                    .small_button("Use the new URL")
                    .on_hover_text(format!("git remote set-url {} {url}", remote.name))
                    .clicked()
            {
                *action = Some(ReposAction::SetRemote {
                    path: clone.abs_path.clone(),
                    name: remote.name.clone(),
                    url: url.clone(),
                    add: false,
                });
            }
        }
        Problem::MissingUpstream { url, .. } => {
            if ui
                .small_button(format!("Add remote \"{upstream_name}\""))
                .on_hover_text(format!("git remote add {upstream_name} {url}"))
                .clicked()
            {
                *action = Some(ReposAction::SetRemote {
                    path: clone.abs_path.clone(),
                    name: upstream_name.to_owned(),
                    url: url.clone(),
                    add: true,
                });
            }
        }
        Problem::NoMainRemote => main_remote_picker(ui, clone, action),
        Problem::OutOfLayout { expected } => {
            if ui.small_button("Move into place").clicked() {
                *action = Some(ReposAction::MoveIntoPlace(vec![layout_move(
                    clone, expected,
                )]));
            }
        }
        Problem::UnqualifiedFolder { expected } => {
            if ui.small_button("Rename folder").clicked() {
                *action = Some(ReposAction::MoveIntoPlace(vec![LayoutMove {
                    source: clone.abs_path.clone(),
                    expected: expected.clone(),
                    owner: None,
                }]));
            }
        }
        _ => {}
    }
}

fn layout_move(clone: &CloneInfo, expected: &str) -> LayoutMove {
    LayoutMove {
        source: clone.abs_path.clone(),
        expected: expected.to_owned(),
        owner: clone
            .repo()
            .and_then(|repo| repo.github_owner())
            .map(str::to_owned),
    }
}

fn short_problem(problem: &Problem) -> String {
    match problem {
        Problem::NoRemotes => "no remotes".to_owned(),
        Problem::NoMainRemote => "pick main remote".to_owned(),
        Problem::NotHosted { .. } => "not hosted".to_owned(),
        Problem::OtherHost { host } => format!("on {host}"),
        Problem::OutOfLayout { .. } => "outside layout".to_owned(),
        Problem::UnqualifiedFolder { .. } => "shared repo name".to_owned(),
        Problem::GitError { .. } => "git error".to_owned(),
        Problem::NotListed => "not listed".to_owned(),
        Problem::NotOnGitHub => "gone from GitHub".to_owned(),
        Problem::Renamed { .. } => "renamed".to_owned(),
        Problem::MissingUpstream { .. } => "no upstream remote".to_owned(),
    }
}

fn describe_problem(problem: &Problem) -> String {
    match problem {
        Problem::NoRemotes => "No remotes".to_owned(),
        Problem::NoMainRemote => "Several remotes, and none is the main one".to_owned(),
        Problem::NotHosted { url } => format!("Main remote isn't a hosted repo: {url}"),
        Problem::OtherHost { host } => format!("Main remote is on {host}, not GitHub"),
        Problem::OutOfLayout { expected } => {
            format!("Not where the layout puts it (expected at {expected})")
        }
        Problem::UnqualifiedFolder { expected } => {
            format!(
                "Shares a repository name with another checkout. Suggested folder is {expected}."
            )
        }
        Problem::GitError { message } => format!("git couldn't read it: {message}"),
        Problem::NotListed => {
            "None of your sources list this repo (as of the last sync)".to_owned()
        }
        Problem::NotOnGitHub => {
            "GitHub says this repo doesn't exist, or the token can't see it".to_owned()
        }
        Problem::Renamed { name, .. } => format!("Renamed or moved on GitHub to {name}"),
        Problem::MissingUpstream { name, .. } => {
            format!("Linked fork, but there's no remote for its parent {name}")
        }
    }
}

fn describe_changes(status: &Status) -> String {
    let mut parts = Vec::new();
    if status.changed > 0 {
        parts.push(format!("{} changed", status.changed));
    }
    if status.untracked > 0 {
        parts.push(format!("{} untracked", status.untracked));
    }
    if status.conflicts > 0 {
        parts.push(format!("{} conflicted", status.conflicts));
    }
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join(", ")
    }
}

fn ahead_behind_text(ahead: u32, behind: u32) -> String {
    match (ahead, behind) {
        (a, 0) => format!("⬆{a}"),
        (0, b) => format!("⬇{b}"),
        (a, b) => format!("⬆{a} ⬇{b}"),
    }
}

fn plural(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};

    use super::*;
    use crate::db::MissingClone;
    use crate::db::Source;
    use crate::db::github::ForkRow;
    use crate::git::import::ImportItem;
    use crate::git::remote_url;
    use crate::git::scan::{Location, Remote, choose_main_remote, find_problems};

    fn remote(name: &str, url: &str) -> Remote {
        Remote {
            name: name.into(),
            url: url.into(),
            parsed: remote_url::parse(url, &[]),
        }
    }

    fn clone(id: i64, rel_path: &str, remotes: Vec<Remote>, status: Status) -> CloneInfo {
        let main = choose_main_remote(&remotes, "me", None);
        let letter = rel_path.chars().next().unwrap();
        CloneInfo {
            id,
            repo_id: None,
            rel_path: rel_path.into(),
            abs_path: PathBuf::from("/home/someone/code").join(rel_path),
            problems: find_problems(rel_path, Location::Letter(letter), &remotes, main),
            remotes,
            main,
            status: Ok(status),
        }
    }

    fn sample_scan() -> ScanResult {
        let clean = Status {
            branch: Some("main".into()),
            head: Some("4f2a9c01de77".into()),
            upstream: Some("me/main".into()),
            ahead_behind: Some((0, 0)),
            ..Default::default()
        };
        ScanResult {
            root: PathBuf::from("/home/someone/code"),
            clones: vec![
                clone(
                    1,
                    "r/react",
                    vec![remote("me", "git@github.com:facebook/react.git")],
                    clean.clone(),
                ),
                clone(
                    2,
                    "r/react~2",
                    vec![
                        remote("me", "git@github.com:someone/react.git"),
                        remote("upstream", "git@github.com:facebook/react.git"),
                    ],
                    Status {
                        ahead_behind: Some((2, 1)),
                        changed: 3,
                        untracked: 1,
                        stashes: 2,
                        ..clean.clone()
                    },
                ),
                clone(
                    3,
                    "t/thing",
                    vec![
                        remote("alice", "git@github.com:alice/thing.git"),
                        remote("bob", "git@github.com:bob/thing.git"),
                    ],
                    clean.clone(),
                ),
                clone(
                    4,
                    "n/notes",
                    vec![],
                    Status {
                        branch: Some("main".into()),
                        untracked: 1,
                        ..Default::default()
                    },
                ),
                clone(
                    5,
                    "x/serde",
                    vec![remote("me", "git@github.com:serde-rs/serde.git")],
                    clean,
                ),
            ],
            strays: vec!["p/photos".into()],
            missing: vec![MissingClone {
                id: 9,
                path: "d/doomed".into(),
                name: Some("someone/doomed".into()),
                since: "2026-11-21 18:00:00".into(),
            }],
            took: Duration::from_millis(40),
        }
    }

    /// The sample scan plus two problems only a sync can find.
    fn synced_scan() -> ScanResult {
        let mut scan = sample_scan();
        scan.clones[0].problems.push(Problem::Renamed {
            name: "meta/react".into(),
            url: "git@github.com:meta/react.git".into(),
        });
        scan.clones[1].problems.push(Problem::MissingUpstream {
            name: "facebook/react".into(),
            url: "git@github.com:facebook/react.git".into(),
        });
        scan
    }

    fn repo_row(
        id: i64,
        full_name: &str,
        language: &str,
        pushed: &str,
        sources: &[Source],
    ) -> RepoRow {
        let (owner, name) = full_name.split_once('/').unwrap();
        RepoRow {
            id,
            owner: owner.into(),
            name: name.into(),
            description: Some(format!("The {name} project")),
            language: Some(language.into()),
            topics: Vec::new(),
            is_fork: false,
            is_archived: false,
            is_private: false,
            pushed_at: Some(format!("{pushed}T12:00:00Z")),
            stars: Some(1),
            sources: sources.to_vec(),
            fork_of: None,
            ignored: false,
        }
    }

    fn sample_catalog() -> Catalog {
        let mut website = repo_row(
            12,
            "myorg/website",
            "TypeScript",
            "2025-02-01",
            &[Source::OrgMember, Source::Contributed],
        );
        website.is_archived = true;
        website.stars = None; // not synced since stars were added
        let mut fork = repo_row(13, "me/react", "JavaScript", "2026-09-01", &[Source::Owned]);
        fork.is_fork = true;
        fork.fork_of = Some(("facebook/react".into(), ForkDecision::Linked));
        fork.stars = Some(0);
        let mut api = repo_row(11, "myorg/api", "Rust", "2026-11-01", &[Source::OrgMember]);
        api.stars = Some(1520);
        let mut old_thing = repo_row(
            14,
            "myorg/old-thing",
            "Perl",
            "2019-01-01",
            &[Source::OrgMember],
        );
        old_thing.ignored = true;
        let mut serde = repo_row(16, "serde-rs/serde", "Rust", "2026-11-02", &[]);
        serde.ignored = true;
        let inbox = vec![
            repo_row(10, "me/dotfiles", "Shell", "2026-11-20", &[Source::Owned]),
            api,
            website,
            fork,
        ];
        let ignored = vec![old_thing.clone(), serde];
        let summary = |row: &RepoRow| RepoSummary {
            description: row.description.clone(),
            language: row.language.clone(),
            is_archived: row.is_archived,
        };
        let mut summaries: HashMap<i64, RepoSummary> = inbox
            .iter()
            .chain(&ignored)
            .map(|r| (r.id, summary(r)))
            .collect();
        summaries.insert(
            20,
            RepoSummary {
                description: Some("The library for web and native user interfaces".into()),
                language: Some("JavaScript".into()),
                is_archived: false,
            },
        );
        Catalog {
            last_sync: Some("2026-11-21 18:00:00".into()),
            relevant: 5,
            inbox,
            ignored,
            ignored_remote: vec![old_thing],
            forks: vec![
                ForkRow {
                    fork_id: 13,
                    fork_name: "me/react".into(),
                    parent_id: 20,
                    parent_name: "facebook/react".into(),
                    decision: ForkDecision::Linked,
                    chosen: false,
                    fork_cloned: false,
                    parent_cloned: false,
                    parent_listed: true,
                    has_upstream_remote: false,
                },
                ForkRow {
                    fork_id: 15,
                    fork_name: "me/serde".into(),
                    parent_id: 21,
                    parent_name: "serde-rs/serde".into(),
                    decision: ForkDecision::Separate,
                    chosen: false,
                    fork_cloned: true,
                    parent_cloned: true,
                    parent_listed: false,
                    has_upstream_remote: false,
                },
            ],
            manual_owners: vec!["rust-lang".into()],
            summaries,
        }
    }

    type State = (ReposPage, Vec<ReposAction>);

    /// Zed supports all launch modes. VS Code can gather folders into a workspace.
    fn launchers() -> Vec<LauncherInfo> {
        vec![
            LauncherInfo {
                name: "Zed".into(),
                is_editor: true,
                each: true,
                together: true,
                add: true,
                project: true,
            },
            LauncherInfo {
                name: "Kate".into(),
                is_editor: true,
                each: true,
                together: false,
                add: false,
                project: false,
            },
            LauncherInfo {
                name: "VS Code".into(),
                is_editor: true,
                each: true,
                together: true,
                add: true,
                project: false,
            },
            LauncherInfo {
                name: "Dolphin".into(),
                is_editor: false,
                each: true,
                together: false,
                add: false,
                project: false,
            },
            LauncherInfo {
                name: "Konsole".into(),
                is_editor: false,
                each: true,
                together: false,
                add: false,
                project: false,
            },
        ]
    }

    fn harness<'a>(builder: egui_kittest::HarnessBuilder<State>) -> Harness<'a, State> {
        let builder = builder.with_context_setup(crate::ui::style::install);
        let mut page = ReposPage::new();
        page.show_remote = false;
        page.scan_finished(Ok(synced_scan()));
        page.set_catalog(sample_catalog());
        let launchers = launchers();
        builder.with_size([1280.0, 560.0]).build_ui_state(
            move |ui, (page, actions): &mut State| {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    let tags = TagIndex::default();
                    let cx = ReposContext {
                        has_clone_root: true,
                        default_remote: "me",
                        upstream_name: "upstream",
                        tags: &tags,
                        repo_tags: &tags,
                        rules: &[],
                        facts: &[],
                        launchers: &launchers,
                        confirm_over: 2,
                    };
                    if let Some(action) = page.show(ui, cx) {
                        actions.push(action);
                    }
                });
            },
            (page, Vec::new()),
        )
    }

    #[test]
    fn one_clone_selected_shows_its_details_in_the_panel() {
        let mut h = harness(Harness::builder());
        h.run();
        assert!(h.query_by_label("Nothing selected").is_none());
        assert!(h.query_by_label("Hide").is_none());
        assert!(h.query_by_label_contains("Select all shown").is_none());
        assert!(h.query_by_label("Deselect").is_none());
        assert!(h.query_by_label("Remotes").is_none());
        h.get_by_label("facebook/react").click();
        h.run();
        assert!(h.query_by_label("1 clone selected").is_none());
        assert!(h.query_by_label_contains("Select all shown").is_none());
        assert!(h.query_by_label("Deselect").is_none());
        assert!(h.query_by_label("Remotes").is_some());
        assert_eq!(
            h.state().0.repositories.selection.single(),
            Some(RowId::Clone(1))
        );
        h.key_press(egui::Key::Escape);
        h.run();
        assert_eq!(h.state().0.repositories.selection.single(), None);
        assert!(h.query_by_label("Remotes").is_none());
        assert!(
            h.query_by_label("Run command…").is_some(),
            "the panel stays"
        );
    }

    #[test]
    fn hiding_the_panel_keeps_the_selection() {
        let mut h = harness(Harness::builder());
        h.run();
        h.get_by_label("facebook/react").click();
        h.run();
        h.get_by_label("Selection (1)").click();
        h.run();
        assert!(h.query_by_label("Remotes").is_none());
        assert!(h.query_by_label("Run command…").is_none());
        assert_eq!(
            h.state().0.repositories.selection.single(),
            Some(RowId::Clone(1))
        );

        // Selecting rows while it's hidden doesn't bring it back.
        h.get_by_label("serde-rs/serde")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        assert!(h.query_by_label("Run command…").is_none());
        assert_eq!(selected_clones(&h), [1, 5]);

        // The toggle above the list counts the selection and shows the panel again.
        h.get_by_label("Selection (2)").click();
        h.run();
        assert!(h.query_by_label("Run command…").is_some());
        assert!(h.query_by_label("2 clones selected").is_none());
        h.get_by_label("Selection (2)").click();
        h.run();
        assert!(h.query_by_label("Run command…").is_none());
        assert_eq!(selected_clones(&h), [1, 5]);

        // Hidden in every view; each keeps its own selection.
        h.get_by_label("Ignored (2)").click();
        h.run();
        assert!(h.query_by_label("Selection (0)").is_some());
        assert!(h.query_by_label("Clone").is_none());
    }

    #[test]
    fn ctrl_a_selects_every_row_shown_and_escape_deselects() {
        let mut h = harness(Harness::builder());
        h.state_mut().0.filter.text = "react".into();
        h.run();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        assert_eq!(selected_clones(&h), [1, 2], "only the rows shown");
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(selected_clones(&h).is_empty());

        // Typing in a field, the keys are the field's.
        h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Search")
            .focus();
        h.run();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        assert!(selected_clones(&h).is_empty());
        h.get_by_label("facebook/react").click();
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Search")
            .focus();
        h.run();
        h.key_press(egui::Key::Escape);
        h.run();
        assert_eq!(selected_clones(&h), [1], "Escape leaves the field");

        // An open menu closes first.
        h.get_by_label("Zed").click();
        h.run();
        assert!(h.query_by_label("Kate").is_some());
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.query_by_label("Kate").is_none());
        assert_eq!(selected_clones(&h), [1]);
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(selected_clones(&h).is_empty());

        // Works with the panel hidden too, and in every view.
        h.get_by_label("Selection (0)").click();
        show_remote_only(&mut h);
        h.run();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        assert_eq!(
            h.state().0.repositories.selection.len(),
            1,
            "react's search"
        );
        assert!(h.query_by_label("Selection (1)").is_some());
    }

    #[test]
    fn the_panel_holds_the_actions_right_of_the_list() {
        let mut h = harness(Harness::builder());
        show_remote_only(&mut h);
        h.run();
        h.get_by_label("me/dotfiles").click();
        h.run();
        let tags_field = h
            .get_by_role_and_label(egui::accesskit::Role::TextInput, "Tags")
            .rect();
        let list = h.get_by_label("Repository ⏶").rect();
        let toggle = h.get_by_label("Selection (1)").rect();
        assert!(toggle.top() > tags_field.bottom());
        assert!(toggle.bottom() < list.top());
        // Nothing between the filters and the list: it all sits in the panel, right of it.
        for label in [
            "Clone",
            "Ignore",
            "Zed",
            "Open…",
            "Dolphin",
            "Konsole",
            "Run command…",
            "Add tag",
        ] {
            let rect = h.get_by_label(label).rect();
            assert!(rect.left() > list.right(), "{label} is in the panel");
            assert!(rect.top() > toggle.bottom(), "{label} is under the filters");
        }
        let actions = h.get_by_label("Actions").rect();
        let clone = h.get_by_label("Clone").rect();
        let open = h.get_by_label("Zed").rect();
        let tags = h.get_by_label("Add tag").rect();
        assert!(actions.bottom() <= clone.top() && clone.top() <= open.top());
        assert!(open.bottom() < tags.top());
        for (title, control) in [
            ("Editor", "Zed"),
            ("Folders", "Dolphin"),
            ("Terminal", "Konsole"),
        ] {
            let target = h.get_by_label(control).rect();
            let label = h.get_by_label(title).rect();
            assert!(label.right() < target.left(), "{title} labels {control}");
            assert!(
                target.y_range().contains(label.center().y),
                "{title} is on the same row"
            );
            assert_eq!(
                target.left(),
                open.left(),
                "{control} aligns with the editor"
            );
        }
    }

    /// Local Clones, top to bottom.
    const CLONE_ORDER: [i64; 5] = [1, 4, 5, 2, 3];

    fn selected_clones(h: &Harness<'_, State>) -> Vec<i64> {
        CLONE_ORDER
            .into_iter()
            .filter(|id| {
                h.state()
                    .0
                    .repositories
                    .selection
                    .contains(RowId::Clone(*id))
            })
            .collect()
    }

    #[test]
    fn clicks_select_one_shift_selects_a_range_and_ctrl_adds_or_removes() {
        let mut h = harness(Harness::builder());
        h.run();
        h.get_by_label("notes").click();
        h.run();
        assert_eq!(selected_clones(&h), [4]);
        assert!(
            h.query_by_label("Remotes").is_some(),
            "one selected: details"
        );
        // A click always selects just what was clicked.
        h.get_by_label("someone/react").click();
        h.run();
        assert_eq!(selected_clones(&h), [2]);

        h.get_by_label("facebook/react")
            .click_modifiers(egui::Modifiers::SHIFT);
        h.run();
        assert_eq!(selected_clones(&h), [1, 4, 5, 2]);
        assert!(h.query_by_label("Selection (4)").is_some());
        assert!(h.query_by_label("Remotes").is_none(), "several: no details");

        h.get_by_label("notes")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        assert_eq!(selected_clones(&h), [1, 5, 2]);
        h.get_by_label("thing")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        assert_eq!(selected_clones(&h), [1, 5, 2, 3]);

        h.get_by_label("thing").click();
        h.run();
        assert_eq!(selected_clones(&h), [3]);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        assert_eq!(selected_clones(&h), CLONE_ORDER);
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(selected_clones(&h).is_empty());
    }

    #[test]
    fn filtering_drops_hidden_rows_from_the_selection() {
        let mut h = harness(Harness::builder());
        h.run();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        h.state_mut().0.filter.text = "react".into();
        h.run();
        assert!(h.query_by_label("Selection (2)").is_some());
        h.state_mut().0.filter.text.clear();
        h.run();
        assert_eq!(selected_clones(&h), [1, 2], "hidden rows don't come back");
    }

    #[test]
    fn the_panel_opens_and_runs_the_selected_clones() {
        let mut h = harness(Harness::builder());
        h.run();
        h.get_by_label("facebook/react").click();
        h.run();
        h.get_by_label("serde-rs/serde")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        h.get_by_label("Zed").click();
        h.run();
        assert_eq!(h.query_all_by_label("Konsole").count(), 1);
        h.get_by_label("Kate").click();
        h.run();
        assert!(h.query_by_label("Kate").is_some());
        assert!(h.query_by_label("Zed").is_none());
        assert!(h.state().1.is_empty(), "choosing an editor doesn't open it");
        h.get_by_label("Open…").click();
        h.run();
        assert!(h.query_by_label("New windows").is_some());
        assert!(h.query_by_label("Current window").is_none());
        assert!(h.query_by_label("Open as one new project").is_none());
        assert!(h.query_by_label("Add to current project").is_none());
        assert!(h.query_by_label("Open as separate projects").is_none());
        h.get_by_label("Open in separate windows").click();
        h.run();
        h.get_by_label("Kate").click();
        h.run();
        h.get_by_label("Zed").click();
        h.run();
        assert!(h.query_by_label("Zed").is_some());
        h.get_by_label("Open…").click();
        h.run();
        let ordered_menu = [
            "Current window",
            "Open as separate projects",
            "Add to current project",
            "New windows",
            "Open as one new project",
            "Open in separate windows",
        ];
        for labels in ordered_menu.windows(2) {
            assert!(
                h.get_by_label(labels[0]).rect().bottom() <= h.get_by_label(labels[1]).rect().top(),
                "{labels:?} are in window order"
            );
        }
        h.get_by_label("Open as one new project").click();
        h.run();
        h.get_by_label("Konsole").click();
        h.run();
        h.get_by_label("Run command…").click();
        h.run();

        // Over the limit (2 in these tests) asks first.
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        h.get_by_label("Open…").click();
        h.run();
        h.get_by_label("Add to current project").click();
        h.run();
        h.get_by_label("Open…").click();
        h.run();
        h.get_by_label("Open as separate projects").click();
        h.run();
        assert!(h.query_by_label("Open 5 windows in Zed?").is_none());
        h.get_by_label("Open…").click();
        h.run();
        h.get_by_label("Open in separate windows").click();
        h.run();
        assert!(h.query_by_label("Open 5 windows in Zed?").is_some());
        h.get_by_label("Open them").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![
                ReposAction::Open {
                    launcher: "Kate".into(),
                    mode: LaunchMode::Each,
                    clone_ids: vec![1, 5],
                },
                ReposAction::Open {
                    launcher: "Zed".into(),
                    mode: LaunchMode::Together {
                        workspace_name: crate::launch::set_name(&[1, 5]),
                    },
                    clone_ids: vec![1, 5],
                },
                ReposAction::Open {
                    launcher: "Konsole".into(),
                    mode: LaunchMode::Each,
                    clone_ids: vec![1, 5],
                },
                ReposAction::RunOn {
                    label: "All Repositories selection".into(),
                    clone_ids: vec![1, 5],
                },
                ReposAction::Open {
                    launcher: "Zed".into(),
                    mode: LaunchMode::AddToWorkspace,
                    clone_ids: CLONE_ORDER.to_vec(),
                },
                ReposAction::Open {
                    launcher: "Zed".into(),
                    mode: LaunchMode::AddProjects,
                    clone_ids: CLONE_ORDER.to_vec(),
                },
                ReposAction::Open {
                    launcher: "Zed".into(),
                    mode: LaunchMode::Each,
                    clone_ids: CLONE_ORDER.to_vec(),
                },
            ]
        );
    }

    #[test]
    fn the_panel_tags_the_selected_clones() {
        let mut h = harness(Harness::builder());
        h.run();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        h.get_by_label("Tag").focus();
        h.run();
        h.get_by_label("Tag").type_text("later");
        h.run();
        h.get_by_label("Add tag").click();
        h.run();
        assert!(
            h.query_by_label("Selection (5)").is_some(),
            "tagging keeps the selection"
        );
        assert_eq!(
            h.state().1,
            vec![ReposAction::Tags(TagsAction::AddTag {
                clone_ids: CLONE_ORDER.to_vec(),
                repo_ids: vec![],
                tag: "later".into()
            })]
        );
    }

    #[test]
    fn ignored_repos_are_hidden_until_unticked() {
        let mut h = harness(Harness::builder());
        // x/serde is a clone of serde-rs/serde, which is ignored.
        if let Some(Ok(scan)) = &mut h.state_mut().0.result {
            scan.clones[4].repo_id = Some(16);
        }
        h.run();
        assert!(h.query_by_label("serde-rs/serde").is_none());
        assert!(h.query_by_label("facebook/react").is_some());
        h.get_by_label("Hide ignored").click();
        h.run();
        assert!(h.query_by_label("serde-rs/serde").is_some());
        assert!(h.query_by_label("ignored").is_some());

        // The toggle is shared, so the Remote List lists ignored repos now too.
        show_remote_only(&mut h);
        h.run();
        assert!(h.query_by_label("ignored").is_some());
        h.get_by_label("Hide ignored").click();
        h.run();
        assert!(h.query_by_label("myorg/old-thing").is_none());
        assert!(h.query_by_label("ignored").is_none());
        h.get_by_label("Hide ignored").click();
        h.run();
        // Everything in Ignored is ignored, so the toggle isn't offered there.
        h.get_by_label("Ignored (2)").click();
        h.run();
        assert!(h.query_by_label("Hide ignored").is_none());
        assert!(h.query_by_label("myorg/old-thing").is_some());
        show_remote_only(&mut h);
        h.run();
        h.get_by_label("myorg/old-thing").click();
        h.run();
        h.get_by_label("Un-ignore").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![ReposAction::SetIgnored {
                repo_ids: vec![14],
                ignored: false
            }]
        );
    }

    #[test]
    fn ignored_repos_with_clones_can_be_opened_run_on_and_tagged() {
        let mut h = harness(Harness::builder());
        // x/serde is a clone of serde-rs/serde, which is ignored.
        if let Some(Ok(scan)) = &mut h.state_mut().0.result {
            scan.clones[4].repo_id = Some(16);
        }
        h.state_mut().0.view = View::Ignored;
        h.run();
        h.get_by_label("myorg/old-thing").click();
        h.run();
        h.get_by_label("Run command…").click();
        h.run();
        assert!(h.state().1.is_empty(), "myorg/old-thing isn't cloned");

        h.get_by_label("serde-rs/serde")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        assert!(h.query_by_label("· 1 not cloned").is_some());
        h.get_by_label("Run command…").click();
        h.run();
        h.get_by_label("Tag").focus();
        h.run();
        h.get_by_label("Tag").type_text("old");
        h.run();
        h.get_by_label("Remove tag").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![
                ReposAction::RunOn {
                    label: "Ignored selection".into(),
                    clone_ids: vec![5],
                },
                ReposAction::Tags(TagsAction::RemoveTag {
                    clone_ids: vec![5],
                    repo_ids: vec![14, 16],
                    tag: "old".into()
                }),
            ]
        );
    }

    #[test]
    fn remote_list_repos_arent_cloned_so_they_cant_be_opened() {
        let mut h = harness(Harness::builder());
        show_remote_only(&mut h);
        h.run();
        h.get_by_label("me/dotfiles").click();
        h.run();
        h.get_by_label("Run command…").click();
        h.run();
        h.get_by_label("Open…").click();
        h.run();
        h.get_by_label("Konsole").click();
        h.run();
        assert!(
            h.query_by_label("Open in a new window").is_none(),
            "the menu is disabled"
        );
        assert!(h.state().1.is_empty());
    }

    #[test]
    fn forks_select_and_act_on_the_forks_clones() {
        let mut h = harness(Harness::builder());
        // x/serde is a clone of the fork me/serde.
        if let Some(Ok(scan)) = &mut h.state_mut().0.result {
            scan.clones[4].repo_id = Some(15);
        }
        h.state_mut().0.view = View::Forks;
        h.run();
        // The button in a row switches the decision without selecting the row.
        h.get_by_label("Separate").click();
        h.run();
        assert!(h.state().0.forks.selection.is_empty());
        h.get_by_label("me/react").click();
        h.run();
        h.get_by_label("me/serde")
            .click_modifiers(egui::Modifiers::SHIFT);
        h.run();
        assert!(h.query_by_label("Selection (2)").is_some());
        h.get_by_label("Run command…").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![
                ReposAction::SetForkDecision {
                    fork_id: 15,
                    parent_id: 21,
                    decision: ForkDecision::Linked
                },
                ReposAction::RunOn {
                    label: "Forks selection".into(),
                    clone_ids: vec![5],
                },
            ]
        );
    }

    #[test]
    fn problems_rows_select_and_show_details_in_their_own_tab() {
        let mut h = harness(Harness::builder());
        h.set_size(egui::vec2(1280.0, 800.0));
        h.state_mut().0.branch = "nothing-like-it".into();
        h.state_mut().0.view = View::Problems;
        h.run();
        // Main remote not chosen, Renamed, Linked forks without upstream, Outside the layout,
        // No remotes.
        let order = [3, 1, 2, 5, 4];
        h.get_by_label("thing").click();
        h.run();
        h.get_by_label("serde-rs/serde")
            .click_modifiers(egui::Modifiers::SHIFT);
        h.run();
        assert_eq!(
            h.state().0.problems_selection.in_order(&order),
            [3, 1, 2, 5]
        );
        h.get_by_label("Run command…").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![ReposAction::RunOn {
                label: "Problems selection".into(),
                clone_ids: vec![3, 1, 2, 5],
            }]
        );

        // Details reopens the panel and selects the clone here, even with an unrelated branch filter.
        h.get_by_label("Selection (4)").click();
        h.run();
        assert!(h.query_by_label("Run command…").is_none());
        h.get_all_by_label("Details").nth(1).unwrap().click();
        h.run();
        assert!(h.state().0.view == View::Problems);
        assert_eq!(h.state().0.problems_selection.single(), Some(1));
        assert!(h.state().0.repositories.selection.is_empty());
        assert_eq!(h.state().0.branch, "nothing-like-it");
        assert!(
            h.get_by_label("Remotes").rect().left()
                > h.get_by_label("Renamed or moved on GitHub (1)")
                    .rect()
                    .right()
        );
        assert!(
            h.query_by_label("git@github.com:facebook/react.git")
                .is_some()
        );
    }

    #[test]
    fn wide_problem_tables_scroll_inside_the_list_pane() {
        let mut h = harness(Harness::builder());
        h.set_size(egui::vec2(700.0, 560.0));
        let page = &mut h.state_mut().0;
        page.view = View::Problems;
        page.problem_show = ProblemShow::Kind(ProblemKind::Renamed);
        let scan = page.result.as_mut().unwrap().as_mut().unwrap();
        let mut renamed = clone(
            1,
            "w/webext-ublacklist-helper~2",
            vec![remote(
                "origin",
                "git@github.com:hyperupcall-experiments/webext-ublacklist-helper.git",
            )],
            Status::default(),
        );
        renamed.problems = vec![Problem::Renamed {
            name: "hyperupcall-projects/webext-ublacklist-helper".into(),
            url: "git@github.com:hyperupcall-projects/webext-ublacklist-helper.git".into(),
        }];
        scan.clones[0] = renamed;
        h.run();

        let heading = h
            .get_by_role_and_label(
                egui::accesskit::Role::Label,
                "Renamed or moved on GitHub (1)",
            )
            .rect();
        let name = h
            .get_by_label("hyperupcall-experiments/webext-ublacklist-helper")
            .rect();
        let path = h.get_by_label("w/webext-ublacklist-helper~2").rect();
        let sidebar = h.get_by_label("Run command…").rect().left();
        let column = h.get_by_label("New repository").rect();
        let rename = h.get_by_label("Use the new URL").rect();
        let details = h.get_by_label("Details").rect();
        assert!(heading.height() > column.height());
        assert!(name.right() < path.left());
        assert!(path.right() < column.left());
        assert!(rename.y_range().contains(name.center().y));
        assert!(
            details.right() > sidebar,
            "the narrow table needs to scroll"
        );

        h.get_by_label("New repository").hover();
        scroll_problems(&h, egui::vec2(-400.0, 0.0));
        h.run();
        let details = h.get_by_label("Details").rect();
        let rename = h.get_by_label("Use the new URL").rect();
        for rect in [rename, details] {
            assert!(rect.right() < sidebar, "{rect:?} crosses the panel");
        }
        assert_eq!(
            h.get_by_label("Renamed or moved on GitHub (1)").rect(),
            heading,
        );
        h.get_by_label("Use the new URL").click();
        h.run();
        assert!(matches!(
            h.state().1.as_slice(),
            [ReposAction::SetRemote { .. }]
        ));
    }

    #[test]
    fn filter_narrows_the_list() {
        let mut h = harness(Harness::builder());
        h.state_mut().0.filter.text = "serde".into();
        h.run();
        assert!(h.query_by_label("serde-rs/serde").is_some());
        assert!(h.query_by_label("facebook/react").is_none());
    }

    #[test]
    fn problems_view_groups_and_acts() {
        let mut h = harness(Harness::builder());
        h.set_size(egui::vec2(1280.0, 900.0));
        h.run();
        h.get_by_label("Problems (7)").click();
        h.run();
        for title in [
            "Missing folders (1)",
            "Main remote not chosen (1)",
            "Renamed or moved on GitHub (1)",
            "Linked forks without an upstream remote (1)",
            "Outside the layout (1)",
            "No remotes (1)",
            "Not git repos (1)",
        ] {
            assert!(h.query_by_label(title).is_some(), "missing section {title}");
        }
        for column in [
            "Missing since (UTC)",
            "Configured remotes",
            "New repository",
            "Parent repository",
            "Expected folder",
        ] {
            h.get_by_label(column);
        }

        h.get_by_label("Forget").click();
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Main remote")
            .click();
        h.run();
        h.get_by_label("bob").click();
        h.run();
        h.get_by_label("Use the new URL").click();
        h.run();
        h.get_by_label("Add remote \"upstream\"").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![
                ReposAction::ForgetClone(9),
                ReposAction::SetMainRemote {
                    clone_id: 3,
                    remote: Some("bob".into())
                },
                ReposAction::SetRemote {
                    path: "/home/someone/code/r/react".into(),
                    name: "me".into(),
                    url: "git@github.com:meta/react.git".into(),
                    add: false,
                },
                ReposAction::SetRemote {
                    path: "/home/someone/code/r/react~2".into(),
                    name: "upstream".into(),
                    url: "git@github.com:facebook/react.git".into(),
                    add: true,
                },
            ]
        );
    }

    /// Like `harness`, with a manual tag on clone 1 and a rule that tags a clone and a remote.
    fn tagged_harness<'a>() -> Harness<'a, State> {
        use std::collections::{BTreeSet, HashMap};

        use crate::tags::{CloneFacts, RuleField};

        let mut page = ReposPage::new();
        page.show_remote = false;
        page.scan_finished(Ok(synced_scan()));
        page.set_catalog(sample_catalog());
        Harness::builder()
            .with_size([1280.0, 640.0])
            .build_ui_state(
                |ui, (page, actions): &mut State| {
                    let facts: Vec<CloneFacts> = page
                        .clones()
                        .unwrap()
                        .iter()
                        .map(|c| CloneFacts::from_clone(c, None))
                        .collect();
                    let rules = vec![Rule {
                        id: 10,
                        pattern: "^(facebook/react|me/dotfiles)$".into(),
                        tag_template: "upstream".into(),
                        ..Rule::new(RuleField::FullName)
                    }];
                    let manual = HashMap::from([(1, BTreeSet::from(["work".to_owned()]))]);
                    let tags = TagIndex::build(&facts, &manual, &rules);
                    let repos: Vec<_> = page
                        .catalog()
                        .unwrap()
                        .inbox
                        .iter()
                        .map(CloneFacts::from_repo)
                        .collect();
                    let repo_tags = TagIndex::build_for_repos(&repos, &HashMap::new(), &rules);
                    egui::CentralPanel::default_margins().show(ui, |ui| {
                        let cx = ReposContext {
                            has_clone_root: true,
                            default_remote: "me",
                            upstream_name: "upstream",
                            tags: &tags,
                            repo_tags: &repo_tags,
                            rules: &rules,
                            facts: &facts,
                            launchers: &[LauncherInfo {
                                name: "VS Code".into(),
                                is_editor: true,
                                each: true,
                                together: true,
                                add: true,
                                project: false,
                            }],
                            confirm_over: 10,
                        };
                        if let Some(action) = page.show(ui, cx) {
                            actions.push(action);
                        }
                    });
                },
                (page, Vec::new()),
            )
    }

    #[test]
    fn details_panel_opens_a_clone() {
        let mut h = tagged_harness();
        h.run();
        h.get_by_label("facebook/react").click();
        h.run();
        h.get_by_label("Open…").click();
        h.run();
        assert!(h.query_by_label("Open in separate windows").is_none());
        h.get_by_label("Open in a new window").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![ReposAction::Open {
                launcher: "VS Code".into(),
                mode: LaunchMode::Each,
                clone_ids: vec![1],
            }]
        );
    }

    #[test]
    fn details_panel_edits_tags() {
        let mut h = tagged_harness();
        h.run();
        h.get_by_label("facebook/react").click();
        h.run();
        assert_eq!(
            h.query_all_by_label("upstream").count(),
            2,
            "the rule tag shows in the Tags column and the details panel"
        );
        h.get_by_label("work ×").click();
        h.run();
        h.get_by_label("Add exception").click();
        h.run();
        h.get_by_label("Tag").focus();
        h.run();
        h.get_by_label("Tag").type_text("Later");
        h.run();
        h.get_by_label("Add tag").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![
                ReposAction::Tags(TagsAction::RemoveTag {
                    clone_ids: vec![1],
                    repo_ids: vec![],
                    tag: "work".into()
                }),
                ReposAction::Tags(TagsAction::SetRuleException {
                    rule_id: 10,
                    target: RuleTarget::Clone(1),
                    excepted: true
                }),
                ReposAction::Tags(TagsAction::AddTag {
                    clone_ids: vec![1],
                    repo_ids: vec![],
                    tag: "Later".into()
                }),
            ]
        );
        assert!(h.state().0.panel.tag_name.is_empty());
    }

    fn show_remote_only(h: &mut Harness<'_, State>) {
        let page = &mut h.state_mut().0;
        page.view = View::All;
        page.show_remote = true;
        page.show_local = false;
    }

    #[test]
    fn remote_selection_adds_a_rule_exception() {
        let mut h = tagged_harness();
        show_remote_only(&mut h);
        h.run();
        h.get_by_label("me/dotfiles").click();
        h.run();
        h.get_by_label("Add exception").click();
        h.run();
        assert_eq!(
            h.state().1,
            [ReposAction::Tags(TagsAction::SetRuleException {
                rule_id: 10,
                target: RuleTarget::Repo(10),
                excepted: true,
            })]
        );
    }

    #[test]
    fn repository_types_can_be_toggled_independently() {
        let mut h = harness(Harness::builder());
        h.state_mut().0.show_remote = true;
        h.run();
        assert!(h.query_by_label("All Repositories (9)").is_some());
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        assert!(h.query_by_label("Selection (9)").is_some());
        h.get_by_label("facebook/react").click();
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Local")
            .click();
        h.run();
        assert!(h.query_by_label("facebook/react").is_none());
        assert!(h.query_by_label("Selection (0)").is_some());
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        assert!(h.query_by_label("Selection (4)").is_some());
        h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Remote")
            .click();
        h.run();
        assert!(h.query_by_label("Repository ⏶").is_none());
        assert!(h.query_by_label("Selection (0)").is_some());
        assert!(h.query_by_label("All Repositories (9)").is_some());
        h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Local")
            .click();
        h.run();
        assert!(h.query_by_label("me/dotfiles").is_none());
        assert!(h.query_by_label("Selection (0)").is_some());
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        assert!(h.query_by_label("Selection (5)").is_some());
    }

    #[test]
    fn the_total_counts_a_repo_with_multiple_clones_once() {
        let catalog = sample_catalog();
        let mut scan = sample_scan();
        let repo_id = catalog.inbox[0].id;
        scan.clones[0].repo_id = Some(repo_id);
        scan.clones[1].repo_id = Some(repo_id);
        // The scan arrived before the refreshed catalog.
        assert_eq!(repository_count(Some(&catalog), Some(&scan)), 7);
        assert_eq!(
            ReposPage::new()
                .remote_repos(Some(&catalog), &scan.clones)
                .count(),
            3
        );
    }

    #[test]
    fn mixed_selection_routes_actions_to_the_correct_rows() {
        let mut h = harness(Harness::builder());
        h.state_mut().0.show_remote = true;
        // Repo IDs and clone IDs are independent and can overlap.
        h.state_mut().0.catalog.as_mut().unwrap().inbox[0].id = 1;
        h.run();
        h.get_by_label("me/dotfiles").click();
        h.run();
        assert!(h.query_by_label("View on GitHub").is_some());
        h.get_by_label("facebook/react")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        assert!(h.query_by_label("Selection (2)").is_some());
        assert!(h.query_by_label("View on GitHub").is_none());
        assert!(h.query_by_label("Remotes").is_none());
        h.get_by_label("Run command…").click();
        h.run();
        h.get_by_label("Tag").focus();
        h.run();
        h.get_by_label("Tag").type_text("work");
        h.run();
        h.get_by_label("Add tag").click();
        h.run();
        h.get_by_label("Ignore").click();
        h.run();
        assert_eq!(
            h.state().1,
            [
                ReposAction::RunOn {
                    label: "All Repositories selection".into(),
                    clone_ids: vec![1],
                },
                ReposAction::Tags(TagsAction::AddTag {
                    clone_ids: vec![1],
                    repo_ids: vec![1],
                    tag: "work".into(),
                }),
                ReposAction::SetIgnored {
                    repo_ids: vec![1],
                    ignored: true
                },
            ]
        );
        assert!(h.query_by_label("Selection (1)").is_some());
        assert!(h.query_by_label("Remotes").is_some());
        assert!(h.query_by_label("Clone").is_none());
    }

    /// Repository names in the Remote List, top to bottom.
    fn remote_list_order(h: &Harness<'_, State>) -> Vec<String> {
        let mut rows: Vec<(f32, String)> =
            ["me/dotfiles", "myorg/api", "myorg/website", "me/react"]
                .into_iter()
                .map(|name| (h.get_by_label(name).rect().top(), name.to_owned()))
                .collect();
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        rows.into_iter().map(|(_, name)| name).collect()
    }

    #[test]
    fn repository_sort_uses_names_for_ties_and_puts_missing_values_last() {
        let mut catalog = sample_catalog();
        catalog.inbox[0].owner = "Me".into();
        catalog.inbox[0].stars = None;
        let rows: Vec<_> = catalog.inbox.iter().map(RepositoryRow::Remote).collect();
        let tags = TagIndex::default();
        let order = |key, descending| {
            let mut rows = rows.clone();
            sort_rows(&mut rows, key, descending, (&tags, &tags));
            rows.iter().map(|row| row.name()).collect::<Vec<_>>()
        };
        assert_eq!(order(SortKey::Name, false)[0], "Me/dotfiles");
        assert_eq!(order(SortKey::Name, true)[3], "Me/dotfiles");
        for descending in [false, true] {
            let key = SortKey::Remote(RepoColumn::Stars);
            assert_eq!(
                order(key, descending)[2..],
                ["Me/dotfiles", "myorg/website"]
            );
        }
    }

    #[test]
    fn catalog_refresh_drops_vanished_ignored_selections() {
        let mut page = ReposPage::new();
        let mut catalog = sample_catalog();
        page.set_catalog(catalog.clone());
        page.ignored
            .selection
            .select_all(&[RowId::Remote(14), RowId::Remote(16)]);
        catalog.ignored.retain(|repo| repo.id == 16);
        page.set_catalog(catalog);
        assert_eq!(page.ignored.selection.single(), Some(RowId::Remote(16)));
    }

    #[test]
    fn remote_list_sorts_by_clicked_column() {
        let mut h = harness(Harness::builder());
        show_remote_only(&mut h);
        h.run();
        assert_eq!(
            remote_list_order(&h),
            ["me/dotfiles", "me/react", "myorg/api", "myorg/website"]
        );
        assert!(h.query_by_label("1,520").is_some(), "stars use separators");

        // Stars start most-first; the repo with no count yet stays last either way.
        h.get_by_label("Stars").click();
        h.run();
        assert!(h.query_by_label("Stars ⏷").is_some());
        assert_eq!(
            remote_list_order(&h),
            ["myorg/api", "me/dotfiles", "me/react", "myorg/website"]
        );
        h.get_by_label("Stars ⏷").click();
        h.run();
        assert_eq!(
            remote_list_order(&h),
            ["me/react", "me/dotfiles", "myorg/api", "myorg/website"]
        );

        // The column title, not the filter's label.
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Language")
            .click();
        h.run();
        assert_eq!(
            remote_list_order(&h),
            ["me/react", "myorg/api", "me/dotfiles", "myorg/website"]
        );
        h.get_by_label("Repository").click();
        h.run();
        h.get_by_label("Repository ⏶").click();
        h.run();
        assert_eq!(
            remote_list_order(&h),
            ["myorg/website", "myorg/api", "me/react", "me/dotfiles"]
        );
    }

    #[test]
    fn remote_list_selects_then_clones_or_ignores() {
        let mut h = harness(Harness::builder());
        h.run();
        show_remote_only(&mut h);
        h.run();
        h.get_by_label("me/dotfiles").click();
        h.run();
        h.get_by_label("myorg/api")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        assert!(h.query_by_label("Selection (2)").is_some());
        h.get_by_label("Clone").click();
        h.run_steps(3); // the cloning spinner never settles
        let Some(ReposAction::Clone(ids)) = h.state_mut().1.pop() else {
            panic!("expected a clone action");
        };
        assert_eq!(
            ids.iter().copied().collect::<HashSet<_>>(),
            HashSet::from([10, 11])
        );
        assert!(h.state().0.cloning.contains(&10));
        assert!(h.query_by_label_contains("Cloning 2 repos").is_some());

        h.get_by_label("myorg/website").click();
        h.run_steps(3); // the cloning spinner never settles
        h.get_by_label("Ignore").click();
        h.run_steps(3); // the cloning spinner never settles
        assert_eq!(
            h.state().1.last(),
            Some(&ReposAction::SetIgnored {
                repo_ids: vec![12],
                ignored: true
            })
        );
        assert!(h.query_by_label("Selection (0)").is_some());
    }

    #[test]
    fn remote_list_filters_and_hides_archived() {
        let mut h = harness(Harness::builder());
        show_remote_only(&mut h);
        h.state_mut().0.filter.language = "rust".into();
        h.run();
        assert!(h.query_by_label("myorg/api").is_some());
        assert!(h.query_by_label("me/dotfiles").is_none());

        h.state_mut().0.filter.language.clear();
        h.run();
        assert!(h.query_by_label("myorg/website").is_some());
        h.get_by_label("Hide archived").click();
        h.run();
        assert!(h.query_by_label("myorg/website").is_none());
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        assert!(h.query_by_label("Selection (3)").is_some());
    }

    #[test]
    fn remote_list_has_no_add_by_hand_but_owners_can_be_removed() {
        let mut h = harness(Harness::builder());
        show_remote_only(&mut h);
        h.run();
        assert!(h.query_by_label("Add by hand").is_none());
        h.get_by_label("×").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![ReposAction::RemoveManualOwner("rust-lang".into())]
        );
    }

    /// Like `harness`, with tags: clone 1 (facebook/react) has `work`; in the Remote List,
    /// me/dotfiles has `later` and myorg/api has `later` and `work`.
    fn tags_harness<'a>(builder: egui_kittest::HarnessBuilder<State>) -> Harness<'a, State> {
        use std::collections::{BTreeSet, HashMap};

        use crate::tags::CloneFacts;

        let builder = builder.with_context_setup(crate::ui::style::install);
        let set = |tags: &[&str]| {
            tags.iter()
                .map(|t| (*t).to_owned())
                .collect::<BTreeSet<_>>()
        };
        let mut page = ReposPage::new();
        page.show_remote = false;
        page.scan_finished(Ok(synced_scan()));
        page.set_catalog(sample_catalog());
        let facts: Vec<CloneFacts> = page
            .clones()
            .unwrap()
            .iter()
            .map(|c| CloneFacts::from_clone(c, None))
            .collect();
        let tags = TagIndex::build(&facts, &HashMap::from([(1, set(&["work"]))]), &[]);
        let catalog = page.catalog().unwrap();
        let repos: Vec<CloneFacts> = catalog
            .inbox
            .iter()
            .chain(&catalog.ignored)
            .map(CloneFacts::from_repo)
            .collect();
        let repo_tags = TagIndex::build_for_repos(
            &repos,
            &HashMap::from([(10, set(&["later"])), (11, set(&["later", "work"]))]),
            &[],
        );
        let launchers = launchers();
        builder.with_size([1280.0, 560.0]).build_ui_state(
            move |ui, (page, actions): &mut State| {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    let cx = ReposContext {
                        has_clone_root: true,
                        default_remote: "me",
                        upstream_name: "upstream",
                        tags: &tags,
                        repo_tags: &repo_tags,
                        rules: &[],
                        facts: &facts,
                        launchers: &launchers,
                        confirm_over: 10,
                    };
                    if let Some(action) = page.show(ui, cx) {
                        actions.push(action);
                    }
                });
            },
            (page, Vec::new()),
        )
    }

    /// The ⏷ menu button right after the field labelled `label`.
    fn menu_after<'h>(h: &'h Harness<'_, State>, label: &str) -> egui_kittest::Node<'h> {
        let field = h
            .get_by_role_and_label(egui::accesskit::Role::TextInput, label)
            .rect();
        h.get_all_by_label("⏷")
            .filter(|menu| {
                let rect = menu.rect();
                rect.left() >= field.right() && field.y_range().contains(rect.center().y)
            })
            .min_by(|a, b| a.rect().left().total_cmp(&b.rect().left()))
            .unwrap()
    }

    fn shown(h: &Harness<'_, State>, names: &[&str]) -> Vec<String> {
        names
            .iter()
            .filter(|n| h.query_by_label(n).is_some())
            .map(|n| (*n).to_owned())
            .collect()
    }

    #[test]
    fn shared_tags_and_type_specific_filters_work_together() {
        let mut h = tags_harness(Harness::builder());
        {
            let page = &mut h.state_mut().0;
            page.show_remote = true;
            page.tag_filter = "work".into();
        }
        h.run();
        let names = ["facebook/react", "myorg/api", "me/dotfiles"];
        assert_eq!(shown(&h, &names), ["facebook/react", "myorg/api"]);
        h.state_mut().0.branch = "!main".into();
        h.run();
        assert_eq!(shown(&h, &names), ["myorg/api"]);
        {
            let page = &mut h.state_mut().0;
            page.branch.clear();
            page.source = SourceFilter::Owned;
        }
        h.run();
        assert_eq!(shown(&h, &names), ["facebook/react"]);
        h.get_by_label("Clear filters").click();
        h.run();
        assert_eq!(shown(&h, &names), names);
    }

    #[test]
    fn remote_list_filters_by_tag_query() {
        let all = ["me/dotfiles", "myorg/api", "myorg/website", "me/react"];
        let mut h = tags_harness(Harness::builder());
        show_remote_only(&mut h);
        h.state_mut().0.tag_filter = "later".into();
        h.run();
        assert_eq!(shown(&h, &all), ["me/dotfiles", "myorg/api"]);

        h.state_mut().0.tag_filter = "later AND NOT work".into();
        h.run();
        assert_eq!(shown(&h, &all), ["me/dotfiles"]);

        h.state_mut().0.tag_filter = "untagged".into();
        h.run();
        assert_eq!(shown(&h, &all), ["myorg/website", "me/react"]);

        // A query still being typed doesn't hide anything, and says what's wrong.
        h.state_mut().0.tag_filter = "work AND".into();
        h.run();
        assert_eq!(shown(&h, &all), all);
        assert!(h.query_by_label_contains("ends too early").is_some());
    }

    #[test]
    fn local_clones_filter_by_tag_query() {
        let all = ["facebook/react", "someone/react", "serde-rs/serde"];
        let mut h = tags_harness(Harness::builder());
        h.state_mut().0.tag_filter = "work".into();
        h.run();
        assert_eq!(shown(&h, &all), ["facebook/react"]);
        h.state_mut().0.tag_filter = "NOT work".into();
        h.run();
        assert_eq!(shown(&h, &all), ["someone/react", "serde-rs/serde"]);
        h.state_mut().0.tag_filter = "untagged".into();
        h.run();
        assert_eq!(shown(&h, &all), ["someone/react", "serde-rs/serde"]);
    }

    #[test]
    fn tag_menu_fills_the_query() {
        let mut h = tags_harness(Harness::builder());
        show_remote_only(&mut h);
        h.run();
        menu_after(&h, "Tags").click();
        h.run();
        // Tags from clones and from repos, alphabetically: later, work.
        h.get_all_by_label("not").next().unwrap().click();
        h.run();
        assert_eq!(h.state().0.tag_filter, "NOT later");
        menu_after(&h, "Tags").click();
        h.run();
        h.get_by_label("untagged").click();
        h.run();
        assert_eq!(h.state().0.tag_filter, "untagged");
    }

    #[test]
    fn tag_menu_counts_this_views_rows() {
        let mut h = tags_harness(Harness::builder());
        show_remote_only(&mut h);
        h.run();
        // (The Stars column has a 1 of its own.)
        let ones = h.query_all_by_label("1").count();
        assert_eq!(h.query_all_by_label("2").count(), 0);
        menu_after(&h, "Tags").click();
        h.run();
        // Untagged: myorg/website and me/react. later: me/dotfiles and myorg/api. work:
        // myorg/api (the clone tagged work isn't in this view).
        assert_eq!(h.query_all_by_label("2").count(), 2, "untagged and later");
        assert_eq!(h.query_all_by_label("1").count(), ones + 1, "work");
    }

    #[test]
    fn unknown_tags_in_the_filter_are_flagged() {
        let mut h = tags_harness(Harness::builder());
        h.state_mut().0.tag_filter = "work OR nosuch".into();
        h.run();
        assert!(h.query_by_label("No repo has the tag nosuch").is_some());
    }

    #[test]
    fn a_whole_tag_group_names_the_run_and_the_workspace() {
        let mut h = tags_harness(Harness::builder());
        h.state_mut().0.tag_filter = "work".into();
        h.run();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        h.get_by_label("Run command…").click();
        h.run();
        h.get_by_label("Zed").click();
        h.run();
        h.get_by_label("VS Code").click();
        h.run();
        h.get_by_label("Open…").click();
        h.run();
        assert!(h.query_by_label("Add to current workspace").is_some());
        assert!(h.query_by_label("Open as a separate project").is_none());
        h.get_by_label("Open in a new window").click();
        h.run();
        // With a search on top, it's no longer just the tag group.
        h.state_mut().0.filter.text = "react".into();
        h.run();
        h.get_by_label("Run command…").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![
                ReposAction::RunOn {
                    label: "work".into(),
                    clone_ids: vec![1],
                },
                ReposAction::Open {
                    launcher: "VS Code".into(),
                    mode: LaunchMode::Together {
                        workspace_name: "work".into(),
                    },
                    clone_ids: vec![1],
                },
                ReposAction::RunOn {
                    label: "All Repositories selection".into(),
                    clone_ids: vec![1],
                },
            ]
        );
    }

    #[test]
    fn remote_list_tags_the_selected_repos() {
        let mut h = tags_harness(Harness::builder());
        show_remote_only(&mut h);
        h.run();
        h.get_by_label("me/dotfiles").click();
        h.run();
        h.get_by_label("myorg/website")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        h.get_by_label("Tag").focus();
        h.run();
        h.get_by_label("Tag").type_text("Some Day");
        h.run();
        h.get_by_label("Add tag").click();
        h.run();
        assert!(
            h.query_by_label("Selection (2)").is_some(),
            "tagging keeps the selection"
        );
        h.get_by_label("Tag").focus();
        h.run();
        h.get_by_label("Tag").type_text("later");
        h.run();
        h.get_by_label("Remove tag").click();
        h.run();

        let actions = std::mem::take(&mut h.state_mut().1);
        let [
            ReposAction::Tags(TagsAction::AddTag {
                clone_ids: added_clones,
                repo_ids: added,
                tag: added_tag,
            }),
            ReposAction::Tags(TagsAction::RemoveTag {
                clone_ids: removed_clones,
                repo_ids: removed,
                tag: removed_tag,
            }),
        ] = actions.as_slice()
        else {
            panic!("expected an add and a remove, got {actions:?}");
        };
        let ids = |v: &[i64]| v.iter().copied().collect::<HashSet<_>>();
        assert!(added_clones.is_empty() && removed_clones.is_empty());
        assert_eq!(ids(added), HashSet::from([10, 12]));
        assert_eq!(ids(removed), HashSet::from([10, 12]));
        assert_eq!(
            (added_tag.as_str(), removed_tag.as_str()),
            ("Some Day", "later")
        );
    }

    #[test]
    fn remote_details_remove_a_manual_tag() {
        let mut h = tags_harness(Harness::builder());
        show_remote_only(&mut h);
        h.run();
        h.get_by_label("me/dotfiles").click();
        h.run();
        h.get_by_label("later ×").click();
        h.run();
        assert_eq!(
            h.state().1,
            [ReposAction::Tags(TagsAction::RemoveTag {
                clone_ids: vec![],
                repo_ids: vec![10],
                tag: "later".into(),
            })]
        );
        assert!(h.query_by_label("Selection (1)").is_some());
    }

    fn sample_import() -> ImportPreview {
        let item =
            |source: &str, name: &str, destination: &str, rename: bool, note: &str| ImportItem {
                source: PathBuf::from("/home/someone/old").join(source),
                name: name.into(),
                destination: destination.into(),
                can_rename_origin: rename,
                notes: vec![note.into()],
            };
        ImportPreview {
            searched: Some("/home/someone/old".into()),
            items: vec![
                item(
                    "react",
                    "facebook/react",
                    "r/react~2",
                    true,
                    "You already have a clone of it at r/react",
                ),
                item("notes", "notes", "n/notes", false, "No remotes"),
                item("lab/tool", "group/tool", "t/tool", true, "On gitlab.com"),
            ],
            in_place: 2,
            skipped: vec![("/home/someone/old/wt".into(), "a linked worktree".into())],
            truncated: false,
        }
    }

    #[test]
    fn add_view_creates_local_or_github_repositories() {
        use egui::accesskit::Role;

        let mut h = harness(Harness::builder());
        h.get_by_label("Add").click();
        h.run();
        assert!(h.query_by_label("New Repository").is_some());
        assert!(h.query_by_label("Import Repository").is_some());
        assert!(h.query_by_label("GitHub owner").is_none());
        assert!(h.query_by_label("GitHub visibility").is_none());
        let enter_name = |h: &mut Harness<'_, State>, name: &str| {
            h.get_by_role_and_label(Role::TextInput, "Repository name")
                .focus();
            h.run();
            h.get_by_role_and_label(Role::TextInput, "Repository name")
                .type_text(name);
            h.run();
        };
        enter_name(&mut h, "local-tool");
        h.get_by_label("Create repository").click();
        h.run_steps(3);
        assert_eq!(
            h.state().1,
            [ReposAction::CreateRepo(CreateRepo {
                name: "local-tool".into(),
                github: None,
            })]
        );
        assert!(h.query_by_label("Creating repository…").is_some());
        h.state_mut().0.repo_created(Ok(CreatedRepo {
            message: "Created local-tool.".into(),
            warning: None,
        }));
        h.run();
        assert!(h.query_by_label("Created local-tool.").is_some());
        h.state_mut().0.set_github_account(Some("octocat"));
        enter_name(&mut h, "hosted-tool");
        h.get_by_label("Also create on GitHub").click();
        h.run();
        assert_eq!(
            h.state().1[1],
            ReposAction::LoadRepositoryOrganizations {
                request: 1,
                account: "octocat".into(),
            }
        );
        h.state_mut()
            .0
            .repository_organizations(1, Ok(vec!["example-org".into()]));
        h.run();
        h.get_by_role_and_label(Role::ComboBox, "GitHub owner")
            .click();
        h.run();
        assert!(h.query_by_label("octocat (personal)").is_some());
        h.get_by_label("example-org").click();
        h.run();
        assert!(h.query_by_label("GitHub visibility").is_some());
        h.get_by_label("Public").click();
        h.run();
        h.get_by_label("Create repository").click();
        h.run_steps(3);
        assert_eq!(
            h.state().1[2],
            ReposAction::CreateRepo(CreateRepo {
                name: "hosted-tool".into(),
                github: Some(crate::backend::GitHubTarget {
                    account: "octocat".into(),
                    organization: Some("example-org".into()),
                    visibility: crate::backend::GitHubVisibility::Public,
                }),
            })
        );
    }

    #[test]
    fn import_url_adds_a_manual_repository_to_all_repositories() {
        use egui::accesskit::Role;

        let mut h = harness(Harness::builder());
        h.state_mut().0.view = View::Add;
        h.run();
        let url = "https://github.com/someone/tool";
        h.get_by_role_and_label(Role::TextInput, "GitHub repository URL")
            .focus();
        h.run();
        h.get_by_role_and_label(Role::TextInput, "GitHub repository URL")
            .type_text(url);
        h.run();
        h.get_by_label("Import repository").click();
        h.run_steps(3);
        assert_eq!(h.state().1, [ReposAction::ImportUrl(url.into())]);
        assert!(h.query_by_label("Importing from GitHub…").is_some());

        let mut db = crate::db::Db::open_in_memory().unwrap();
        db.add_manual_repo(&crate::db::RepoMeta {
            node_id: "M".into(),
            owner: "someone".into(),
            name: "tool".into(),
            ..Default::default()
        })
        .unwrap();
        h.state_mut().0.set_catalog(db.catalog().unwrap());
        h.state_mut()
            .0
            .import_url_finished(Ok("Imported someone/tool.".into()));
        h.run();
        assert!(h.query_by_label("Imported someone/tool.").is_some());
        show_remote_only(&mut h);
        h.run();
        assert!(h.query_by_label("someone/tool").is_some());
        assert!(h.query_by_label("Manual").is_some());
    }

    #[test]
    fn import_moves_the_selected_repos() {
        let mut h = harness(Harness::builder());
        h.state_mut().0.view = View::Add;
        h.state_mut().0.import_preview(Ok(sample_import()));
        h.run();
        assert!(h.query_by_label("3 selected").is_some());
        assert!(h.query_by_label("· 2 already in place").is_some());
        h.get_by_label("n/notes").click();
        h.run();
        h.get_by_label("Move 2 into place").click();
        h.run();
        let moves = |source: &str, destination: &str| ImportMove {
            source: PathBuf::from("/home/someone/old").join(source),
            destination: destination.into(),
            rename_origin: true,
        };
        assert_eq!(
            h.state().1,
            vec![ReposAction::Import(vec![
                moves("react", "r/react~2"),
                moves("lab/tool", "t/tool")
            ])]
        );
        assert!(
            h.query_by_label_contains("Moving 2 repos into place")
                .is_some()
        );
        assert!(
            h.query_by_label("Move 2 into place").is_none(),
            "the preview is cleared"
        );
    }

    #[test]
    fn unticking_rename_keeps_origin() {
        let mut h = harness(Harness::builder());
        h.state_mut().0.view = View::Add;
        h.state_mut().0.import_preview(Ok(sample_import()));
        h.run();
        h.get_by_label("Rename the remote \"origin\" to \"me\"")
            .click();
        h.run();
        h.get_by_label("Move 3 into place").click();
        h.run();
        let Some(ReposAction::Import(moves)) = h.state().1.first() else {
            panic!("expected an import");
        };
        assert!(moves.iter().all(|m| !m.rename_origin));
    }

    #[test]
    fn problems_move_directly_and_still_link_stray_folders_to_import() {
        let mut h = harness(Harness::builder());
        h.set_size(egui::vec2(1280.0, 780.0));
        h.run();
        h.get_by_label("Problems (7)").click();
        h.run();
        h.get_by_label("Move into place").click();
        h.run();
        assert!(h.state().0.view == View::Problems);
        assert!(
            h.get_by_label("Move into place")
                .accesskit_node()
                .is_disabled()
        );
        h.state_mut()
            .0
            .layout_moves_finished(Ok("Moved 1 repo into place.".into()));
        h.run();
        assert!(h.query_by_label("Moved 1 repo into place.").is_some());
        h.get_by_label("Expected folder").hover();
        scroll_problems(&h, egui::vec2(0.0, -400.0));
        h.run();
        h.get_by_label("Look for repos inside").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![
                ReposAction::MoveIntoPlace(vec![LayoutMove {
                    source: "/home/someone/code/x/serde".into(),
                    expected: "s/serde".into(),
                    owner: Some("serde-rs".into()),
                }]),
                ReposAction::PreviewImport {
                    folder: Some("/home/someone/code/p/photos".into()),
                    paths: vec![],
                },
            ]
        );
        assert_eq!(h.state().0.add.folder, "/home/someone/code/p/photos");
    }

    #[test]
    fn problems_can_rename_the_unqualified_checkout() {
        let mut h = harness(Harness::builder());
        let page = &mut h.state_mut().0;
        page.view = View::Problems;
        page.problem_show = ProblemShow::Kind(ProblemKind::UnqualifiedFolder);
        let scan = page.result.as_mut().unwrap().as_mut().unwrap();
        scan.clones[0].problems.push(Problem::UnqualifiedFolder {
            expected: "r/react+facebook".into(),
        });
        h.run();
        h.get_by_label("Rename folder").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![ReposAction::MoveIntoPlace(vec![LayoutMove {
                source: "/home/someone/code/r/react".into(),
                expected: "r/react+facebook".into(),
                owner: None,
            }])]
        );
    }

    #[test]
    fn move_all_runs_directly_for_the_shown_clones() {
        let mut h = harness(Harness::builder());
        let page = &mut h.state_mut().0;
        page.view = View::Problems;
        page.problem_show = ProblemShow::Kind(ProblemKind::OutOfLayout);
        let scan = page.result.as_mut().unwrap().as_mut().unwrap();
        scan.clones.push(clone(
            6,
            "x/serde~2",
            vec![remote("origin", "git@github.com:serde-rs/serde.git")],
            Status::default(),
        ));
        h.run();
        h.get_by_label("Move all 2 into place").click();
        h.run();
        assert!(h.state().0.view == View::Problems);
        assert_eq!(
            h.state().1,
            vec![ReposAction::MoveIntoPlace(
                ["x/serde", "x/serde~2"]
                    .map(|source| LayoutMove {
                        source: PathBuf::from("/home/someone/code").join(source),
                        expected: "s/serde".into(),
                        owner: Some("serde-rs".into()),
                    })
                    .to_vec(),
            )],
        );
    }

    fn scroll_problems(h: &Harness<'_, State>, delta: egui::Vec2) {
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        });
    }

    #[test]
    fn fork_decisions() {
        let mut h = harness(Harness::builder());
        h.run();
        h.get_by_label("Forks (2)").click();
        h.run();
        for label in [
            "Fork Repository",
            "Upstream Repository",
            "Linked / Separate",
            "Notes",
            "facebook/react",
            "upstream listed",
            "upstream not in your sources",
            "cloned without upstream remote",
        ] {
            assert!(h.query_by_label_contains(label).is_some(), "{label}");
        }
        assert!(h.query_by_label_contains("ndecided").is_none());
        // The button shows the decision; clicking it switches to the other one.
        h.get_by_label("Linked").click();
        h.run();
        h.get_by_label("Separate").click();
        h.run();
        assert_eq!(
            h.state().1,
            vec![
                ReposAction::SetForkDecision {
                    fork_id: 13,
                    parent_id: 20,
                    decision: ForkDecision::Separate
                },
                ReposAction::SetForkDecision {
                    fork_id: 15,
                    parent_id: 21,
                    decision: ForkDecision::Linked
                }
            ]
        );
    }

    const CLONES: [&str; 5] = [
        "facebook/react",
        "someone/react",
        "thing",
        "notes",
        "serde-rs/serde",
    ];

    #[test]
    fn local_clones_search_chosen_fields() {
        let mut h = harness(Harness::builder());
        // facebook/react's repo has a description from the last sync.
        if let Some(Ok(scan)) = &mut h.state_mut().0.result {
            scan.clones[0].repo_id = Some(20);
        }
        h.state_mut().0.filter.text = "react".into();
        h.run();
        assert_eq!(shown(&h, &CLONES), ["facebook/react", "someone/react"]);

        // Owner only: "react" is nobody's name.
        h.get_by_label("Name").click();
        h.run();
        assert_eq!(shown(&h, &CLONES), Vec::<String>::new());
        assert!(h.query_by_label("Nothing matches the filter.").is_some());
        h.state_mut().0.filter.text = "someone".into();
        h.run();
        assert_eq!(shown(&h, &CLONES), ["someone/react"]);

        // The last field on can't be turned off.
        h.get_by_label("Owner").click();
        h.run();
        assert!(h.state().0.filter.fields.owner);

        // Description only.
        h.get_by_label("Description").click();
        h.run();
        h.get_by_label("Owner").click();
        h.run();
        h.state_mut().0.filter.text = "native".into();
        h.run();
        assert_eq!(shown(&h, &CLONES), ["facebook/react"]);
    }

    #[test]
    fn local_clones_filter_by_language_and_archived() {
        let mut h = harness(Harness::builder());
        if let Some(Ok(scan)) = &mut h.state_mut().0.result {
            scan.clones[0].repo_id = Some(20); // facebook/react, JavaScript
            scan.clones[4].repo_id = Some(11); // as if it were myorg/api: Rust
        }
        h.state_mut().0.filter.language = "javascript, Rust".into();
        h.run();
        assert_eq!(shown(&h, &CLONES), ["facebook/react", "serde-rs/serde"]);
        h.state_mut().0.filter.language = "Cobol".into();
        h.run();
        assert!(h.query_by_label("No repo is in Cobol").is_some());

        h.state_mut().0.filter.language.clear();
        h.state_mut()
            .0
            .catalog
            .as_mut()
            .unwrap()
            .summaries
            .get_mut(&20)
            .unwrap()
            .is_archived = true;
        h.run();
        assert_eq!(shown(&h, &CLONES), CLONES);
        h.get_by_label("Hide archived").click();
        h.run();
        assert_eq!(
            shown(&h, &CLONES),
            ["someone/react", "thing", "notes", "serde-rs/serde"]
        );
    }

    #[test]
    fn language_menu_picks_languages() {
        let mut h = harness(Harness::builder());
        show_remote_only(&mut h);
        h.run();
        menu_after(&h, "Language").click();
        h.run();
        let checkbox = |h: &Harness<'_, State>, label: &str| {
            h.get_by_role_and_label(egui::accesskit::Role::CheckBox, label)
                .click();
        };
        checkbox(&h, "Rust");
        h.run();
        checkbox(&h, "Shell");
        h.run();
        assert_eq!(h.state().0.filter.language, "Rust, Shell");
        checkbox(&h, "Rust");
        h.run();
        assert_eq!(h.state().0.filter.language, "Shell");
    }

    #[test]
    fn local_clones_filter_by_branch() {
        let mut h = harness(Harness::builder());
        if let Some(Ok(scan)) = &mut h.state_mut().0.result {
            if let Ok(status) = &mut scan.clones[1].status {
                status.branch = Some("feature/hooks".into());
            }
            if let Ok(status) = &mut scan.clones[2].status {
                status.branch = None; // detached
            }
        }
        for (branch, expected) in [
            ("feat", &["someone/react"][..]),
            ("!main", &["someone/react", "thing"][..]),
            ("!main, !hooks", &["thing"][..]),
            (
                "hooks, MAIN",
                &["facebook/react", "someone/react", "notes", "serde-rs/serde"][..],
            ),
        ] {
            h.state_mut().0.branch = branch.into();
            h.run();
            assert_eq!(shown(&h, &CLONES), expected, "{branch}");
        }

        // The menu lists branches, most used first.
        h.state_mut().0.branch.clear();
        h.run();
        menu_after(&h, "Branch").click();
        h.run();
        h.get_all_by_label("not").next().unwrap().click();
        h.run();
        assert_eq!(h.state().0.branch, "!main");
    }

    #[test]
    fn clear_filters_empties_the_fields() {
        let mut h = harness(Harness::builder());
        h.run();
        assert!(h.query_by_label("Clear filters").is_none());
        {
            let page = &mut h.state_mut().0;
            page.filter.text = "nothing like it".into();
            page.branch = "dev".into();
            page.show = Show::Stashes;
            page.filter.hide_archived = true;
        }
        h.run();
        assert_eq!(shown(&h, &CLONES), Vec::<String>::new());
        h.get_by_label("Clear filters").click();
        h.run();
        assert_eq!(shown(&h, &CLONES), CLONES);
        assert!(h.state().0.filter.hide_archived, "toggles stay");
        assert!(h.query_by_label("Clear filters").is_none());
    }

    #[test]
    fn remote_list_filters_by_source() {
        let all = ["me/dotfiles", "myorg/api", "myorg/website", "me/react"];
        let mut h = harness(Harness::builder());
        show_remote_only(&mut h);
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Source")
            .click();
        h.run();
        h.get_by_label("Org member").click();
        h.run();
        assert_eq!(shown(&h, &all), ["myorg/api", "myorg/website"]);
        h.state_mut().0.source = SourceFilter::Contributed;
        h.run();
        assert_eq!(shown(&h, &all), ["myorg/website"]);
    }

    #[test]
    fn forks_filter_by_show_and_search() {
        let mut h = harness(Harness::builder());
        h.state_mut().0.view = View::Forks;
        h.run();
        assert!(h.query_by_label("me/react").is_some());
        assert!(h.query_by_label("me/serde").is_some());
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Show")
            .click();
        h.run();
        h.get_by_label("Separate forks").click();
        h.run();
        assert!(h.query_by_label("me/react").is_none());
        assert!(h.query_by_label("me/serde").is_some());

        // The search looks at the upstream too.
        h.state_mut().0.fork_show = ForkShow::All;
        h.state_mut().0.filter.text = "facebook".into();
        h.run();
        assert!(h.query_by_label("me/react").is_some());
        assert!(h.query_by_label("me/serde").is_none());

        // Language goes by the fork (me/react is JavaScript).
        h.state_mut().0.filter.text.clear();
        h.state_mut().0.filter.language = "javascript".into();
        h.run();
        assert!(h.query_by_label("me/react").is_some());
        assert!(h.query_by_label("me/serde").is_none());
    }

    #[test]
    fn problems_show_one_section() {
        let mut h = harness(Harness::builder());
        h.state_mut().0.view = View::Problems;
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Show")
            .click();
        h.run();
        h.get_by_label("No remotes").click();
        h.run();
        assert!(h.query_by_label("No remotes (1)").is_some());
        assert!(h.query_by_label("Missing folders (1)").is_none());
        assert!(h.query_by_label("Not git repos (1)").is_none());

        // Folders without a repo match by name.
        h.state_mut().0.problem_show = ProblemShow::All;
        h.state_mut().0.filter.text = "photos".into();
        h.run();
        assert!(h.query_by_label("Not git repos (1)").is_some());
        assert!(h.query_by_label("No remotes (1)").is_none());
        h.state_mut().0.filter.text = "zzz".into();
        h.run();
        assert!(h.query_by_label("Nothing matches the filter.").is_some());
    }

    #[test]
    fn filters_sit_between_the_tabs_and_the_list() {
        use egui::accesskit::Role;

        let mut h = harness(Harness::builder());
        h.set_size(egui::vec2(1440.0, 560.0));
        h.state_mut().0.show_remote = true;
        h.state_mut().0.filter.text = "react".into();
        h.run();
        let tabs = h.get_by_label("All Repositories (9)").rect();
        let search = h.get_by_role_and_label(Role::TextInput, "Search").rect();
        let tags = h.get_by_role_and_label(Role::TextInput, "Tags").rect();
        let clear = h.get_by_label("Clear filters").rect();
        let remote = h.get_by_role_and_label(Role::CheckBox, "Remote").rect();
        let local = h.get_by_role_and_label(Role::CheckBox, "Local").rect();
        let branch = h.get_by_role_and_label(Role::TextInput, "Branch").rect();
        let header = h.get_by_label("Repository ⏶").rect();
        assert!(tabs.bottom() < search.top());
        assert!(search.right() < tags.left() && tags.right() < clear.left());
        assert!(tags.bottom() < remote.top() && clear.bottom() < remote.top());
        assert!(remote.right() < local.left() && local.right() < branch.left());
        assert!(branch.bottom() < header.top());

        h.set_size(egui::vec2(700.0, 560.0));
        h.run();
        let add = h.get_by_label("Add").rect();
        let sync = h.get_by_label("Sync with GitHub").rect();
        let tags = h.get_by_role_and_label(Role::TextInput, "Tags").rect();
        let clear = h.get_by_label("Clear filters").rect();
        assert!(add.bottom() <= sync.top());
        assert!(tags.right() < clear.left() && tags.y_range().intersects(clear.y_range()));

        // Add has no filters.
        h.get_by_label("Add").click();
        h.run();
        assert!(h.query_by_label("Search").is_none());
    }

    #[test]
    fn tags_sits_left_of_add_with_only_its_own_search() {
        use egui::accesskit::Role;

        let mut h = harness(Harness::builder());
        h.run();
        let problems = h.get_by_label("Problems (7)").rect();
        let tags_tab = h
            .get_all_by_label("Tags")
            .find(|node| node.rect().top() < problems.bottom())
            .unwrap();
        let tags = tags_tab.rect();
        let add = h.get_by_label("Add").rect();
        assert!(problems.right() < tags.left() && tags.right() < add.left());

        tags_tab.click();
        h.state_mut().0.filter.text = "react".into();
        h.run();
        // The shared filters are about repos; the search here is the rules' own.
        assert!(h.query_by_label("Language").is_none());
        assert!(h.query_by_label("Hide archived").is_none());
        assert!(h.query_by_label("Clear filters").is_none());
        assert!(h.query_by_label_contains("No rules yet").is_some());
        h.get_by_role_and_label(Role::TextInput, "Search").focus();
        h.run();
        h.get_by_role_and_label(Role::TextInput, "Search")
            .type_text("lang");
        h.run();
        assert!(h.state().0.tags.has_search());
        h.get_by_label("Clear filters").click();
        h.run();
        assert!(h.query_by_label("Clear filters").is_none());
        assert_eq!(
            h.state().0.filter.text,
            "react",
            "the shared search is left alone"
        );
    }

    #[test]
    fn branch_specs() {
        assert!(branch_matches("", None));
        assert!(branch_matches(" , ! ", Some("main")));
        assert!(branch_matches("Main", Some("main")));
        assert!(!branch_matches("main", None));
        assert!(branch_matches("!main", None));
        assert!(branch_matches("dev, main", Some("main")));
        assert!(!branch_matches("dev, !main", Some("main")));
        assert!(!branch_matches("dev, !old", Some("dev-old")));
    }

    /// Renders the views to PNGs for a visual check. Only runs when
    /// `REPOSITORY_DEPOT_UI_SHOTS` names a folder: `REPOSITORY_DEPOT_UI_SHOTS=/tmp/shots cargo test ui_shots`.
    #[test]
    fn ui_shots() {
        let Some(dir) = std::env::var_os("REPOSITORY_DEPOT_UI_SHOTS").map(PathBuf::from) else {
            return;
        };
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = tags_harness(Harness::builder().with_theme(egui::Theme::Light).wgpu());
        h.state_mut().0.show_remote = true;
        h.run();
        h.render()
            .unwrap()
            .save(dir.join("all_repositories.png"))
            .unwrap();
        h.get_by_label("me/dotfiles").click();
        h.run();
        h.get_by_label("facebook/react")
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
        h.render()
            .unwrap()
            .save(dir.join("mixed_selection.png"))
            .unwrap();
        h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Remote")
            .click();
        h.run();
        h.get_by_label("someone/react").click();
        h.run();
        h.render().unwrap().save(dir.join("clones.png")).unwrap();
        h.get_by_label("facebook/react")
            .click_modifiers(egui::Modifiers::SHIFT);
        h.run();
        h.render()
            .unwrap()
            .save(dir.join("clones_selected.png"))
            .unwrap();
        h.get_by_label("Selection (4)").click();
        h.run();
        h.render()
            .unwrap()
            .save(dir.join("clones_panel_hidden.png"))
            .unwrap();
        h.get_by_label("Selection (4)").click();
        h.run();
        h.state_mut().0.branch = "!main".into();
        h.state_mut().0.filter.language = "Cobol".into();
        h.set_size(egui::vec2(700.0, 560.0));
        h.run();
        h.render()
            .unwrap()
            .save(dir.join("clones_narrow.png"))
            .unwrap();
        h.state_mut().0.clear_filters();
        h.set_size(egui::vec2(1280.0, 560.0));
        h.run();
        h.get_by_label("Problems (7)").click();
        h.run();
        h.get_by_label("thing").click();
        h.run();
        h.get_by_label("someone/react")
            .click_modifiers(egui::Modifiers::SHIFT);
        h.run();
        h.render().unwrap().save(dir.join("problems.png")).unwrap();
        show_remote_only(&mut h);
        h.run();
        h.get_by_label("myorg/api").click();
        h.run();
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Stars")
            .click();
        h.run();
        h.render()
            .unwrap()
            .save(dir.join("remote_list.png"))
            .unwrap();
        h.state_mut().0.tag_filter = "later".into();
        h.run();
        h.render()
            .unwrap()
            .save(dir.join("remote_list_tagged.png"))
            .unwrap();
        h.state_mut().0.tag_filter.clear();
        h.get_by_label("Hide ignored").click();
        h.run();
        h.render()
            .unwrap()
            .save(dir.join("remote_list_ignored.png"))
            .unwrap();
        h.get_by_label("Hide ignored").click();
        h.run();
        h.get_by_label("Forks (2)").click();
        h.run();
        h.render().unwrap().save(dir.join("forks.png")).unwrap();
        h.get_all_by_label("Tags")
            .min_by(|a, b| a.rect().top().total_cmp(&b.rect().top()))
            .unwrap()
            .click();
        h.run();
        h.render().unwrap().save(dir.join("tags_view.png")).unwrap();
        h.state_mut().0.add.folder = "/home/someone/old".into();
        h.state_mut().0.import_preview(Ok(sample_import()));
        h.get_by_label("Add").click();
        h.run();
        h.render().unwrap().save(dir.join("add.png")).unwrap();
    }

    #[test]
    fn ahead_behind_labels() {
        assert_eq!(ahead_behind_text(2, 0), "⬆2");
        assert_eq!(ahead_behind_text(0, 5), "⬇5");
        assert_eq!(ahead_behind_text(2, 5), "⬆2 ⬇5");
    }

    #[test]
    fn change_descriptions() {
        let status = Status {
            changed: 3,
            untracked: 1,
            ..Default::default()
        };
        assert_eq!(describe_changes(&status), "3 changed, 1 untracked");
        assert_eq!(describe_changes(&Status::default()), "none");
    }
}
