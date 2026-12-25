//! The Add view: create repositories or import them from GitHub or a folder.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eframe::egui;
use egui_extras::{Column, TableBuilder};

use crate::backend::{CreateRepo, CreatedRepo, GitHubTarget, GitHubVisibility, ImportMove};
use crate::config;
use crate::git::import::ImportPreview;
use crate::ui::repos::ReposAction;

enum OrganizationList {
    Idle,
    Loading(u64),
    Loaded(Result<Vec<String>, String>),
}

pub struct AddPage {
    new_name: String,
    create_on_github: bool,
    github_account: Option<String>,
    organization: Option<String>,
    organizations: OrganizationList,
    org_request: u64,
    visibility: GitHubVisibility,
    creating: bool,
    create_result: Option<Result<CreatedRepo, String>>,
    repo_url: String,
    importing_url: bool,
    url_result: Option<Result<String, String>>,
    pub folder: String,
    searching: bool,
    preview: Option<Result<ImportPreview, String>>,
    /// Indices into the preview's items.
    selected: HashSet<usize>,
    rename_origin: bool,
}

impl AddPage {
    pub fn new() -> Self {
        Self {
            new_name: String::new(),
            create_on_github: false,
            github_account: None,
            organization: None,
            organizations: OrganizationList::Idle,
            org_request: 0,
            visibility: GitHubVisibility::Private,
            creating: false,
            create_result: None,
            repo_url: String::new(),
            importing_url: false,
            url_result: None,
            folder: String::new(),
            searching: false,
            preview: None,
            selected: HashSet::new(),
            rename_origin: true,
        }
    }

    pub fn repo_created(&mut self, result: Result<CreatedRepo, String>) {
        self.creating = false;
        if result.is_ok() {
            self.new_name.clear();
            self.create_on_github = false;
            self.organization = None;
            self.visibility = GitHubVisibility::Private;
        }
        self.create_result = Some(result);
    }

    pub fn set_github_account(&mut self, login: Option<&str>) {
        self.github_account = login.map(str::to_owned);
        self.organization = None;
        self.organizations = OrganizationList::Idle;
    }

    pub fn repository_organizations(&mut self, request: u64, result: Result<Vec<String>, String>) {
        if matches!(self.organizations, OrganizationList::Loading(pending) if pending == request) {
            self.organizations = OrganizationList::Loaded(result);
        }
    }

    fn show_github_owner(&mut self, ui: &mut egui::Ui, action: &mut Option<ReposAction>) {
        let Some(account) = &self.github_account else {
            ui.horizontal_wrapped(|ui| {
                ui.label("Sign in to choose a GitHub owner.");
                if ui.button("Open Settings").clicked() {
                    *action = Some(ReposAction::OpenSettings);
                }
            });
            return;
        };

        ui.horizontal_wrapped(|ui| {
            let label = ui.label("GitHub owner");
            egui::ComboBox::from_id_salt("new_repo_github_owner")
                .selected_text(self.organization.as_deref().unwrap_or(account))
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut self.organization,
                        None,
                        format!("{account} (personal)"),
                    );
                    match &self.organizations {
                        OrganizationList::Loaded(Ok(orgs)) => {
                            for org in orgs {
                                ui.selectable_value(&mut self.organization, Some(org.clone()), org);
                            }
                            if orgs.is_empty() {
                                ui.weak("No organizations available");
                            }
                        }
                        OrganizationList::Loaded(Err(_)) => {
                            ui.weak("Organizations couldn't be loaded");
                        }
                        OrganizationList::Idle | OrganizationList::Loading(_) => {
                            ui.weak("Loading organizations…");
                        }
                    }
                })
                .response
                .labelled_by(label.id);
            if let OrganizationList::Loaded(Err(error)) = &self.organizations
                && ui
                    .button("Retry organizations")
                    .on_hover_text(error)
                    .clicked()
            {
                self.organizations = OrganizationList::Idle;
            }
        });
    }

    fn show_new_repo(
        &mut self,
        ui: &mut egui::Ui,
        has_clone_root: bool,
        action: &mut Option<ReposAction>,
    ) {
        ui.heading("New Repository");
        if !has_clone_root {
            ui.horizontal_wrapped(|ui| {
                ui.label("Set a clone root to choose where repositories are created.");
                if ui.button("Open Settings").clicked() {
                    *action = Some(ReposAction::OpenSettings);
                }
            });
            return;
        }

        ui.add_enabled_ui(!self.creating, |ui| {
            let mut entered = false;
            ui.horizontal_wrapped(|ui| {
                let label = ui.label("Repository name");
                let field = ui
                    .add(egui::TextEdit::singleline(&mut self.new_name).desired_width(240.0))
                    .labelled_by(label.id);
                entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.checkbox(&mut self.create_on_github, "Also create on GitHub");
            });
            if self.create_on_github {
                self.show_github_owner(ui, action);
                ui.horizontal_wrapped(|ui| {
                    ui.label("GitHub visibility");
                    ui.radio_value(&mut self.visibility, GitHubVisibility::Private, "Private");
                    ui.radio_value(&mut self.visibility, GitHubVisibility::Public, "Public");
                });
            }
            let name = self.new_name.trim();
            let can_create = !self.creating
                && !name.is_empty()
                && (!self.create_on_github || self.github_account.is_some());
            if (ui
                .add_enabled(can_create, egui::Button::new("Create repository"))
                .clicked()
                || entered)
                && can_create
            {
                self.creating = true;
                self.create_result = None;
                *action = Some(ReposAction::CreateRepo(CreateRepo {
                    name: name.to_owned(),
                    github: self
                        .github_account
                        .as_ref()
                        .filter(|_| self.create_on_github)
                        .map(|account| GitHubTarget {
                            account: account.clone(),
                            organization: self.organization.clone(),
                            visibility: self.visibility,
                        }),
                }));
            }
        });
        if self.creating {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Creating repository…");
            });
        } else if let Some(result) = &self.create_result {
            match result {
                Ok(created) => {
                    ui.label(&created.message);
                    if let Some(warning) = &created.warning {
                        ui.colored_label(ui.visuals().warn_fg_color, warning);
                    }
                }
                Err(error) => {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            }
        }
    }

    pub fn searching(&mut self) {
        self.searching = true;
    }

    pub fn set_folder(&mut self, path: &Path) {
        self.folder = path.display().to_string();
    }

    pub fn set_preview(&mut self, preview: Result<ImportPreview, String>) {
        self.searching = false;
        self.selected = match &preview {
            Ok(preview) => (0..preview.items.len()).collect(),
            Err(_) => HashSet::new(),
        };
        self.preview = Some(preview);
    }

    pub fn url_finished(&mut self, result: Result<String, String>) {
        self.importing_url = false;
        if result.is_ok() {
            self.repo_url.clear();
        }
        self.url_result = Some(result);
    }

    fn show_url_import(&mut self, ui: &mut egui::Ui, action: &mut Option<ReposAction>) {
        ui.horizontal_wrapped(|ui| {
            let label = ui.label("GitHub repository URL");
            let field = ui
                .add_enabled(
                    !self.importing_url,
                    egui::TextEdit::singleline(&mut self.repo_url)
                        .hint_text("https://github.com/owner/repo")
                        .desired_width(380.0),
                )
                .labelled_by(label.id);
            let can_import = !self.importing_url && !self.repo_url.trim().is_empty();
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui
                .add_enabled(can_import, egui::Button::new("Import repository"))
                .clicked()
                || entered)
                && can_import
            {
                self.importing_url = true;
                self.url_result = None;
                *action = Some(ReposAction::ImportUrl(self.repo_url.trim().to_owned()));
            }
        });
        if self.importing_url {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Importing from GitHub…");
            });
        } else if let Some(result) = &self.url_result {
            match result {
                Ok(message) => ui.label(message),
                Err(error) => ui.colored_label(ui.visuals().error_fg_color, error),
            };
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        has_clone_root: bool,
        default_remote: &str,
        action: &mut Option<ReposAction>,
    ) {
        self.show_new_repo(ui, has_clone_root, action);
        ui.separator();
        ui.heading("Import Repository");
        self.show_url_import(ui, action);
        ui.add_space(8.0);
        self.show_folder_import(ui, default_remote, action);
        if action.is_none()
            && has_clone_root
            && self.create_on_github
            && !self.creating
            && matches!(self.organizations, OrganizationList::Idle)
            && let Some(account) = &self.github_account
        {
            self.org_request += 1;
            self.organizations = OrganizationList::Loading(self.org_request);
            *action = Some(ReposAction::LoadRepositoryOrganizations {
                request: self.org_request,
                account: account.clone(),
            });
        }
    }

    fn show_folder_import(
        &mut self,
        ui: &mut egui::Ui,
        default_remote: &str,
        action: &mut Option<ReposAction>,
    ) {
        ui.weak(
            "Moves git repos into the clone root's layout. They're moved, not copied, unless \
             they're on another disk.",
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let label = ui.label("Folder");
            let field = ui
                .add(
                    egui::TextEdit::singleline(&mut self.folder)
                        .hint_text("~/old-projects")
                        .desired_width(380.0),
                )
                .labelled_by(label.id);
            if ui.button("Browse…").clicked() {
                *action = Some(ReposAction::PickImportFolder);
            }
            let can_search = !self.folder.trim().is_empty() && !self.searching;
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui
                .add_enabled(can_search, egui::Button::new("Find repos"))
                .clicked()
                || entered)
                && can_search
            {
                *action = Some(ReposAction::PreviewImport {
                    folder: Some(config::expand_tilde(self.folder.trim())),
                    paths: Vec::new(),
                });
            }
        });
        ui.add_space(4.0);

        if self.searching {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Looking for repos…");
            });
            return;
        }
        let Some(preview) = &self.preview else {
            return;
        };
        let preview = match preview {
            Ok(preview) => preview,
            Err(error) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
                return;
            }
        };

        ui.horizontal(|ui| {
            ui.label(format!("{} to move", preview.items.len()));
            if preview.in_place > 0 {
                ui.weak(format!("· {} already in place", preview.in_place));
            }
            if !preview.skipped.is_empty() {
                let lines: Vec<String> = preview
                    .skipped
                    .iter()
                    .map(|(path, why)| format!("{}: {why}", path.display()))
                    .collect();
                ui.weak(format!("· {} skipped", preview.skipped.len()))
                    .on_hover_text(lines.join("\n"));
            }
            if preview.truncated {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "· stopped early: that folder tree is very big, so pick a smaller one",
                );
            }
        });
        if preview.items.is_empty() {
            ui.weak("Nothing to move.");
            return;
        }

        if preview.items.iter().any(|i| i.can_rename_origin) {
            ui.checkbox(
                &mut self.rename_origin,
                format!("Rename the remote \"origin\" to \"{default_remote}\""),
            );
        }
        ui.horizontal(|ui| {
            if ui.button("Select all").clicked() {
                self.selected = (0..preview.items.len()).collect();
            }
            if ui.button("Select none").clicked() {
                self.selected.clear();
            }
            let count = self.selected.len();
            ui.label(format!("{count} selected"));
            let label = format!("Move {count} into place");
            if ui
                .add_enabled(count > 0, egui::Button::new(label))
                .clicked()
            {
                let mut indices: Vec<usize> = self.selected.iter().copied().collect();
                indices.sort_unstable();
                let moves = indices
                    .into_iter()
                    .map(|i| &preview.items[i])
                    .map(|item| ImportMove {
                        source: item.source.clone(),
                        destination: item.destination.clone(),
                        rename_origin: self.rename_origin && item.can_rename_origin,
                    })
                    .collect();
                *action = Some(ReposAction::Import(moves));
            }
        });
        ui.add_space(4.0);

        let searched = preview.searched.clone();
        let from = |source: &PathBuf| match searched
            .as_deref()
            .and_then(|s| source.strip_prefix(s).ok())
        {
            Some(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
            _ => source.display().to_string(),
        };
        ui.style_mut().interaction.selectable_labels = false;
        let row_height = ui.text_style_height(&egui::TextStyle::Body) + 8.0;
        TableBuilder::new(ui)
            .id_salt("import_table")
            .striped(true)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(
                Column::initial(240.0)
                    .at_least(120.0)
                    .clip(true)
                    .resizable(true),
            )
            .column(
                Column::initial(240.0)
                    .at_least(100.0)
                    .clip(true)
                    .resizable(true),
            )
            .column(
                Column::initial(160.0)
                    .at_least(80.0)
                    .clip(true)
                    .resizable(true),
            )
            .column(Column::remainder().at_least(120.0).clip(true))
            .header(22.0, |mut header| {
                for title in ["Repository", "From", "To", "Notes"] {
                    header.col(|ui| {
                        ui.strong(title);
                    });
                }
            })
            .body(|body| {
                body.rows(row_height, preview.items.len(), |mut row| {
                    let index = row.index();
                    let item = &preview.items[index];
                    let selected = self.selected.contains(&index);
                    row.set_selected(selected);
                    row.col(|ui| {
                        ui.label(&item.name);
                    });
                    row.col(|ui| {
                        ui.weak(from(&item.source))
                            .on_hover_text(item.source.display().to_string());
                    });
                    row.col(|ui| {
                        ui.label(&item.destination);
                    });
                    row.col(|ui| {
                        let mut notes = item.notes.clone();
                        if self.rename_origin && item.can_rename_origin {
                            notes.push(format!("renames origin to {default_remote}"));
                        }
                        let text = notes.join(" · ");
                        ui.weak(&text).on_hover_text(notes.join("\n"));
                    });
                    if row.response().clicked() {
                        if selected {
                            self.selected.remove(&index);
                        } else {
                            self.selected.insert(index);
                        }
                    }
                });
            });
    }

    /// Clears the preview once its moves have started.
    pub fn moves_started(&mut self) {
        self.preview = None;
        self.selected.clear();
    }
}
