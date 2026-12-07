//! GitHub repository columns and the Forks view.

use std::cmp::Ordering;
use std::collections::HashSet;

use eframe::egui;
use egui_extras::{Column, TableBuilder};

use crate::db::github::ForkRow;
use crate::db::{Catalog, ForkDecision, RepoRow, Source};
use crate::git::scan::CloneInfo;
use crate::ui::filter::{Item, Matcher};
use crate::ui::repos::ReposAction;
use crate::ui::selection::{Extras, PanelContext, Selection, SelectionPanel, Targets};
use crate::ui::thousands;
use crate::ui::{cmp_text, present_first, sort_header};

/// The columns a list can be sorted by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SortKey {
    Sources,
    Language,
    Stars,
    Pushed,
    Description,
}

impl SortKey {
    /// Counts and dates read best biggest or newest first.
    pub(super) fn starts_descending(self) -> bool {
        matches!(self, SortKey::Stars | SortKey::Pushed)
    }
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Sources => "Sources",
            Self::Language => "Language",
            Self::Stars => "Stars",
            Self::Pushed => "Last push",
            Self::Description => "Description",
        }
    }

    pub(super) fn compare(self, a: &RepoRow, b: &RepoRow, descending: bool) -> Ordering {
        match self {
            Self::Sources => present_first(
                Some(&a.sources).filter(|s| !s.is_empty()),
                Some(&b.sources).filter(|s| !s.is_empty()),
                descending,
                Ord::cmp,
            ),
            Self::Language => {
                present_first(text(&a.language), text(&b.language), descending, |x, y| {
                    cmp_text(x, y)
                })
            }
            Self::Stars => present_first(a.stars, b.stars, descending, Ord::cmp),
            Self::Pushed => present_first(
                a.pushed_at.as_deref(),
                b.pushed_at.as_deref(),
                descending,
                Ord::cmp,
            ),
            Self::Description => present_first(
                text(&a.description),
                text(&b.description),
                descending,
                |x, y| cmp_text(x, y),
            ),
        }
    }

    pub(super) fn cell(self, ui: &mut egui::Ui, repo: &RepoRow) {
        match self {
            Self::Sources => {
                let labels: Vec<&str> = repo.sources.iter().map(|s| s.label()).collect();
                ui.weak(labels.join(" · "));
            }
            Self::Language => {
                ui.label(repo.language.as_deref().unwrap_or(""));
            }
            Self::Stars => match repo.stars {
                Some(stars) => {
                    ui.label(thousands(u64::from(stars)));
                }
                None => {
                    ui.weak("—")
                        .on_hover_text("Sync with GitHub to fetch the star count");
                }
            },
            Self::Pushed => {
                let date = repo.pushed_at.as_deref().unwrap_or("");
                ui.weak(date.get(..10).unwrap_or(date));
            }
            Self::Description => {
                let description = repo.description.as_deref().unwrap_or("");
                ui.weak(description).on_hover_text(description);
            }
        }
    }
}

/// Which source a repo needs to show in the Remote List or Ignored.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourceFilter {
    Any,
    Owned,
    OrgMember,
    Collaborator,
    Contributed,
    ByHand,
}

impl SourceFilter {
    pub const ALL: [SourceFilter; 6] = [
        SourceFilter::Any,
        SourceFilter::Owned,
        SourceFilter::OrgMember,
        SourceFilter::Collaborator,
        SourceFilter::Contributed,
        SourceFilter::ByHand,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SourceFilter::Any => "Any source",
            SourceFilter::Owned => "Owned",
            SourceFilter::OrgMember => "Org member",
            SourceFilter::Collaborator => "Collaborator",
            SourceFilter::Contributed => "Contributed",
            SourceFilter::ByHand => "Added by hand",
        }
    }

    pub(super) fn matches(self, sources: &[Source]) -> bool {
        let has = |source| sources.contains(&source);
        match self {
            SourceFilter::Any => true,
            SourceFilter::Owned => has(Source::Owned),
            SourceFilter::OrgMember => has(Source::OrgMember),
            SourceFilter::Collaborator => has(Source::Collaborator),
            SourceFilter::Contributed => has(Source::Contributed),
            SourceFilter::ByHand => has(Source::ManualRepo) || has(Source::ManualOwner),
        }
    }
}

/// What the filter sees of a repo in the Remote List or Ignored.
pub(super) fn repo_item(row: &RepoRow) -> Item<'_> {
    Item {
        owner: Some(&row.owner),
        name: &row.name,
        folder: None,
        description: row.description.as_deref(),
        language: row.language.as_deref(),
        ignored: row.ignored,
        archived: row.is_archived,
    }
}

fn text(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|v| !v.trim().is_empty())
}

/// `mark_ignored`: say so when the repo is ignored (where that isn't a given).
pub(super) fn name_cell(ui: &mut egui::Ui, repo: &RepoRow, cloning: bool, mark_ignored: bool) {
    ui.label(repo.full_name());
    if cloning {
        ui.spinner();
        ui.weak("cloning");
    }
    if mark_ignored && repo.ignored {
        ui.weak("ignored")
            .on_hover_text("In the Ignored list. Un-ignore to keep it on the Remote List.");
    }
    if let Some((parent, decision)) = &repo.fork_of {
        let text = match decision {
            ForkDecision::Linked => "linked fork",
            ForkDecision::Separate => "separate fork",
        };
        ui.weak(text).on_hover_text(format!(
            "Fork of {parent} ({}). Change it in the Forks view.",
            decision.label().to_lowercase()
        ));
    }
    if repo.is_archived {
        ui.weak("archived");
    }
    if repo.is_private {
        ui.weak("private");
    }
}

/// The owners added by hand, each with a button to stop listing their repos. Shows nothing
/// when there are none.
pub(super) fn manual_owners(
    ui: &mut egui::Ui,
    owners: &[String],
    action: &mut Option<ReposAction>,
) {
    if owners.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.weak("Owners added:");
        for owner in owners {
            ui.label(owner);
            if ui
                .small_button("×")
                .on_hover_text(format!("Stop listing every repo of {owner}"))
                .clicked()
            {
                *action = Some(ReposAction::RemoveManualOwner(owner.clone()));
            }
        }
    });
    ui.add_space(4.0);
}

/// The columns the Forks table can be sorted by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ForkSort {
    Fork,
    Upstream,
    Decision,
    Notes,
}

/// Which forks the Forks view lists.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ForkShow {
    All,
    Linked,
    Separate,
    Cloned,
    MissingUpstream,
    Chosen,
}

impl ForkShow {
    pub const ALL: [ForkShow; 6] = [
        ForkShow::All,
        ForkShow::Linked,
        ForkShow::Separate,
        ForkShow::Cloned,
        ForkShow::MissingUpstream,
        ForkShow::Chosen,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ForkShow::All => "All forks",
            ForkShow::Linked => "Linked forks",
            ForkShow::Separate => "Separate forks",
            ForkShow::Cloned => "Cloned forks",
            ForkShow::MissingUpstream => "Linked, but no upstream remote",
            ForkShow::Chosen => "Set by you",
        }
    }

    fn matches(self, fork: &ForkRow) -> bool {
        match self {
            ForkShow::All => true,
            ForkShow::Linked => fork.decision == ForkDecision::Linked,
            ForkShow::Separate => fork.decision == ForkDecision::Separate,
            ForkShow::Cloned => fork.fork_cloned,
            ForkShow::MissingUpstream => {
                fork.decision == ForkDecision::Linked
                    && fork.fork_cloned
                    && !fork.has_upstream_remote
            }
            ForkShow::Chosen => fork.chosen,
        }
    }
}

/// What the Forks view needs besides the catalog.
pub struct ForksContext<'a> {
    pub matcher: &'a Matcher,
    pub show: ForkShow,
    /// IDs of ignored repos.
    pub ignored: &'a HashSet<i64>,
    /// The scanned clones, to open or run on the clones of the selected forks.
    pub clones: &'a [CloneInfo],
}

/// The fork's side of a row: hiding and the language go by the fork. The search looks at the
/// upstream too.
fn fork_items<'a>(
    fork: &'a ForkRow,
    catalog: &'a Catalog,
    ignored: &HashSet<i64>,
) -> [Item<'a>; 2] {
    let item = |id: i64, full_name: &'a str| {
        let (owner, name) = match full_name.split_once('/') {
            Some((owner, name)) => (Some(owner), name),
            None => (None, full_name),
        };
        let summary = catalog.summaries.get(&id);
        Item {
            owner,
            name,
            folder: None,
            description: summary.and_then(|s| s.description.as_deref()),
            language: summary.and_then(|s| s.language.as_deref()),
            ignored: ignored.contains(&id),
            archived: summary.is_some_and(|s| s.is_archived),
        }
    };
    [
        item(fork.fork_id, &fork.fork_name),
        item(fork.parent_id, &fork.parent_name),
    ]
}

/// Selection (by fork ID) and sort order of the Forks table.
pub struct ForksState {
    pub selection: Selection,
    sort: ForkSort,
    descending: bool,
}

impl ForksState {
    pub fn new() -> Self {
        Self {
            selection: Selection::new(),
            sort: ForkSort::Fork,
            descending: false,
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, label: &str, key: ForkSort) {
        sort_header(ui, label, key, &mut self.sort, &mut self.descending, false);
    }
}

/// One entry in a fork's Notes column.
struct Note {
    text: &'static str,
    hover: &'static str,
    /// Something to fix rather than just to know.
    warn: bool,
}

impl Note {
    fn new(text: &'static str, hover: &'static str) -> Self {
        Self {
            text,
            hover,
            warn: false,
        }
    }
}

fn fork_notes(fork: &ForkRow) -> Vec<Note> {
    let mut notes = Vec::new();
    if fork.has_upstream_remote {
        notes.push(Note::new(
            "cloned with upstream remote",
            "A clone of the fork has a remote for the upstream.",
        ));
    } else if fork.fork_cloned {
        notes.push(match fork.decision {
            ForkDecision::Linked => Note {
                text: "cloned without upstream remote",
                hover: "Linked, but the fork's clone has no remote for the upstream. Add it \
                        from Problems, or make the fork Separate.",
                warn: true,
            },
            ForkDecision::Separate => Note::new(
                "cloned without upstream remote",
                "The fork's clone is set up on its own, with no remote for the upstream.",
            ),
        });
    }
    if fork.parent_cloned {
        notes.push(Note::new(
            "upstream cloned",
            "The upstream has a clone of its own.",
        ));
    }
    notes.push(if fork.parent_listed {
        Note::new(
            "upstream listed",
            "One of your sources lists the upstream too. While the fork is linked, the \
             upstream stays out of the Remote List.",
        )
    } else {
        Note::new(
            "upstream not in your sources",
            "No source lists the upstream; it's known only as this fork's parent.",
        )
    });
    notes.push(if fork.chosen {
        Note::new("set by you", "Syncs and scans won't change it.")
    } else {
        Note::new(
            "default",
            "Linked, unless the fork has a clone and none of its clones has a remote for \
             the upstream. Syncs and scans keep it current until you click the button.",
        )
    });
    notes
}

fn notes_text(notes: &[Note]) -> String {
    notes.iter().map(|n| n.text).collect::<Vec<_>>().join(" · ")
}

/// Sorts by `key`, ties by fork then upstream name.
fn sort_forks(rows: &mut [(&ForkRow, String)], key: ForkSort, descending: bool) {
    rows.sort_by(|(a, a_notes), (b, b_notes)| {
        let order = match key {
            ForkSort::Fork => cmp_text(&a.fork_name, &b.fork_name),
            ForkSort::Upstream => cmp_text(&a.parent_name, &b.parent_name),
            ForkSort::Decision => a.decision.as_str().cmp(b.decision.as_str()),
            ForkSort::Notes => cmp_text(a_notes, b_notes),
        };
        let order = if descending { order.reverse() } else { order };
        order
            .then_with(|| cmp_text(&a.fork_name, &b.fork_name))
            .then_with(|| cmp_text(&a.parent_name, &b.parent_name))
    });
}

/// Every fork with its upstream, and whether the two are linked. Selecting rows selects the
/// forks, to open, run on or tag their clones from the panel.
pub fn forks_view(
    ui: &mut egui::Ui,
    catalog: &Catalog,
    cx: &ForksContext<'_>,
    state: &mut ForksState,
    (panel, panel_cx): (&mut SelectionPanel, &PanelContext<'_>),
    action: &mut Option<ReposAction>,
) {
    let mut shown: Vec<(&ForkRow, String)> = catalog
        .forks
        .iter()
        .filter(|f| {
            let [fork, parent] = fork_items(f, catalog, cx.ignored);
            cx.show.matches(f)
                && cx.matcher.keeps(&fork)
                && cx.matcher.text_matches(&[fork, parent])
        })
        .map(|f| (f, notes_text(&fork_notes(f))))
        .collect();
    sort_forks(&mut shown, state.sort, state.descending);
    let order: Vec<i64> = shown.iter().map(|(f, _)| f.fork_id).collect();
    panel.update(&mut state.selection, &order);
    let targets = Targets::repos(state.selection.in_order(&order), cx.clones);
    panel.show(
        ui,
        (&mut state.selection, &order),
        &targets,
        panel_cx,
        Extras::default(),
        action,
    );

    ui.weak(
        "Linked: a fork you contribute from. Its clone gets the upstream as a remote, and the \
         upstream leaves the Remote List. Separate: a hard fork; fork and upstream are handled \
         on their own, with no upstream remote. Forks are linked by default, unless your clone \
         of the fork has no remote for the upstream. Click a button to switch it.",
    );
    ui.add_space(4.0);

    if shown.is_empty() {
        ui.weak(if catalog.forks.is_empty() {
            "No forks yet. They show up here after a sync."
        } else {
            "Nothing matches the filter."
        });
        return;
    }

    ui.style_mut().interaction.selectable_labels = false;
    let row_height = ui.spacing().interact_size.y + 6.0;
    egui::ScrollArea::horizontal()
        .id_salt("forks_scroll")
        .auto_shrink(false)
        .show(ui, |ui| {
            TableBuilder::new(ui)
                .id_salt("forks_table")
                .striped(true)
                .sense(egui::Sense::click())
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(
                    Column::initial(260.0)
                        .at_least(140.0)
                        .clip(true)
                        .resizable(true),
                )
                .column(
                    Column::initial(260.0)
                        .at_least(140.0)
                        .clip(true)
                        .resizable(true),
                )
                .column(Column::initial(125.0).at_least(115.0))
                .column(Column::remainder().at_least(160.0).clip(true))
                .header(24.0, |mut header| {
                    for (title, key) in [
                        ("Fork Repository", ForkSort::Fork),
                        ("Upstream Repository", ForkSort::Upstream),
                        ("Linked / Separate", ForkSort::Decision),
                        ("Notes", ForkSort::Notes),
                    ] {
                        header.col(|ui| state.header(ui, title, key));
                    }
                })
                .body(|body| {
                    body.rows(row_height, shown.len(), |mut row| {
                        let (fork, _) = shown[row.index()];
                        row.set_selected(state.selection.contains(fork.fork_id));
                        row.col(|ui| {
                            ui.label(&fork.fork_name);
                        });
                        row.col(|ui| {
                            ui.label(&fork.parent_name);
                        });
                        row.col(|ui| {
                            let other = fork.decision.toggled();
                            let hover = match fork.decision {
                                ForkDecision::Linked => {
                                    "Linked: the fork's clone gets the upstream as a remote, and \
                                     the upstream leaves the Remote List."
                                }
                                ForkDecision::Separate => {
                                    "Separate: fork and upstream are handled on their own."
                                }
                            };
                            let button = egui::Button::new(fork.decision.label())
                                .min_size(egui::vec2(80.0, 0.0));
                            if ui
                                .add(button)
                                .on_hover_text(format!(
                                    "{hover}\nClick to make it {}.",
                                    other.label()
                                ))
                                .clicked()
                            {
                                *action = Some(ReposAction::SetForkDecision {
                                    fork_id: fork.fork_id,
                                    parent_id: fork.parent_id,
                                    decision: other,
                                });
                            }
                        });
                        row.col(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            for (i, note) in fork_notes(fork).into_iter().enumerate() {
                                if i > 0 {
                                    ui.weak(" · ");
                                }
                                let text = if note.warn {
                                    egui::RichText::new(note.text).color(ui.visuals().warn_fg_color)
                                } else {
                                    egui::RichText::new(note.text)
                                        .color(ui.visuals().weak_text_color())
                                };
                                ui.label(text).on_hover_text(note.hover);
                            }
                        });
                        state.selection.handle(&row.response(), &order, row.index());
                    });
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_filter_groups_the_by_hand_sources() {
        let sources = [Source::Contributed, Source::ManualOwner];
        for (filter, expected) in [
            (SourceFilter::Any, true),
            (SourceFilter::Contributed, true),
            (SourceFilter::ByHand, true),
            (SourceFilter::Owned, false),
        ] {
            assert_eq!(filter.matches(&sources), expected, "{filter:?}");
        }
        assert!(SourceFilter::Any.matches(&[]));
        assert!(!SourceFilter::ByHand.matches(&[]));
    }

    #[test]
    fn fork_show_options() {
        let mut fork = fork_row(1, "me/a", "up/a", ForkDecision::Linked);
        let shown = |fork: &ForkRow| {
            ForkShow::ALL
                .into_iter()
                .filter(|show| show.matches(fork))
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(&fork), [ForkShow::All, ForkShow::Linked]);
        fork.fork_cloned = true;
        fork.chosen = true;
        assert_eq!(
            shown(&fork),
            [
                ForkShow::All,
                ForkShow::Linked,
                ForkShow::Cloned,
                ForkShow::MissingUpstream,
                ForkShow::Chosen
            ]
        );
        fork.has_upstream_remote = true;
        fork.decision = ForkDecision::Separate;
        fork.chosen = false;
        assert_eq!(
            shown(&fork),
            [ForkShow::All, ForkShow::Separate, ForkShow::Cloned]
        );
    }

    fn fork_row(id: i64, fork: &str, parent: &str, decision: ForkDecision) -> ForkRow {
        ForkRow {
            fork_id: id,
            fork_name: fork.into(),
            parent_id: 100 + id,
            parent_name: parent.into(),
            decision,
            chosen: false,
            fork_cloned: false,
            parent_cloned: false,
            parent_listed: true,
            has_upstream_remote: false,
        }
    }

    #[test]
    fn forks_sort_by_each_column_with_ties_by_name() {
        let mut unlisted = fork_row(1, "me/zed", "Acme/zed", ForkDecision::Linked);
        unlisted.parent_listed = false;
        let separate = fork_row(2, "Me/alpha", "other/alpha", ForkDecision::Separate);
        let mut chosen = fork_row(3, "me/beta", "acme/beta", ForkDecision::Linked);
        chosen.chosen = true;
        let rows = [&unlisted, &separate, &chosen];
        let order = |key, descending| {
            let mut sorted: Vec<_> = rows
                .iter()
                .map(|f| (*f, notes_text(&fork_notes(f))))
                .collect();
            sort_forks(&mut sorted, key, descending);
            sorted.iter().map(|(f, _)| f.fork_id).collect::<Vec<_>>()
        };
        assert_eq!(order(ForkSort::Fork, false), [2, 3, 1], "case-insensitive");
        assert_eq!(order(ForkSort::Fork, true), [1, 3, 2]);
        assert_eq!(order(ForkSort::Upstream, false), [3, 1, 2]);
        // Linked before Separate; ties by fork name in either direction.
        assert_eq!(order(ForkSort::Decision, false), [3, 1, 2]);
        assert_eq!(order(ForkSort::Decision, true), [2, 3, 1]);
        // "upstream listed · default" < "upstream listed · set by you" < "upstream not …"
        assert_eq!(order(ForkSort::Notes, false), [2, 3, 1]);
    }

    #[test]
    fn fork_notes_flag_a_linked_fork_whose_clone_lacks_the_upstream() {
        let mut fork = fork_row(1, "me/a", "up/a", ForkDecision::Linked);
        fork.fork_cloned = true;
        fork.chosen = true;
        let notes = fork_notes(&fork);
        assert_eq!(
            notes_text(&notes),
            "cloned without upstream remote · upstream listed · set by you"
        );
        assert!(notes[0].warn);
        fork.decision = ForkDecision::Separate;
        assert!(!fork_notes(&fork)[0].warn);
        fork.has_upstream_remote = true;
        fork.parent_cloned = true;
        fork.chosen = false;
        assert_eq!(
            notes_text(&fork_notes(&fork)),
            "cloned with upstream remote · upstream cloned · upstream listed · default"
        );
    }
}
