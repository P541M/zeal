//! Git & Worktrees: where new worktrees go, what Review compares, GitHub accounts, and branch
//! discovery consent.

use super::{
    group_label, grouped_card, option_pill, row_divider, section_heading, segment_pill,
    segmented_group, setting_row, status_badge,
};
use crate::actions::sanitize_single_line;
use crate::right_pane::format_relative_time;
use crate::settings_model::{GitPreferences, SettingsSection};
use crate::theme::{ThemeTokens, font_size};
use crate::views::{ZealGuiApp, text_tooltip};
use gpui::{
    Context, FontWeight, IntoElement, ParentElement, SharedString, Styled, div, prelude::*, px,
};
use zeal_core::config::{ReviewComparison, ReviewDefaults};
use zeal_protocol::{ClientCommand, GitHubAccountSummary, PullDiscoveryPolicy, RepoPullDiscovery};

/// Longest path shown in one line. The rest is in the tooltip.
const MAX_SHOWN_PATH: usize = 64;

/// Keeps the start and the end of a long path, which tell it apart.
fn elide_middle(text: &str) -> String {
    let count = text.chars().count();
    if count <= MAX_SHOWN_PATH {
        return text.to_string();
    }
    let head: String = text.chars().take(MAX_SHOWN_PATH / 3).collect();
    let tail: String = text
        .chars()
        .skip(count - (MAX_SHOWN_PATH * 2 / 3))
        .collect();
    format!("{head}…{tail}")
}

fn note(text: impl Into<SharedString>, color: u32) -> gpui::Div {
    div()
        .px(px(12.0))
        .py(px(9.0))
        .text_size(px(font_size::TRIGGER))
        .text_color(ThemeTokens::color(color))
        .child(text.into())
}

/// A title above a full path, so that a long one never pushes a control out of the card.
fn path_block(
    app: &ZealGuiApp,
    id: (&'static str, usize),
    title: String,
    path: &str,
    tokens: &ThemeTokens,
) -> gpui::Div {
    let full = app.state.shown_name(&sanitize_single_line(path));
    let mono_family = app.state.appearance.mono_font_family();
    div()
        .w_full()
        .px(px(12.0))
        .py(px(10.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(font_size::BASE))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(title),
        )
        .child(
            div()
                .id(id)
                .w_full()
                .font_family(mono_family)
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(elide_middle(&full))
                .tooltip(text_tooltip(full, tokens)),
        )
}

pub(super) fn render_git_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let preferences = app.state.settings.git_preferences.as_ref();
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_heading(
            "Git & Worktrees",
            "Where new worktrees go, what Review compares, and what Zeal may ask GitHub.",
            tokens,
        ))
        .child(group_label("Worktrees", tokens))
        .child(worktree_card(app, preferences, tokens, cx))
        .child(group_label("Review defaults", tokens))
        .child(review_card(app, tokens, cx))
        .child(group_label("GitHub connection", tokens))
        .child(accounts_card(app, tokens, cx))
        .child(group_label("Pull request discovery", tokens))
        .child(discovery_card(app, preferences, tokens, cx))
}

fn worktree_card(
    app: &ZealGuiApp,
    preferences: Option<&GitPreferences>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let configured = app.state.settings.parsed_config.worktrees.root.as_ref();
    let location = preferences.map(|p| &p.worktrees);
    let path = location
        .and_then(|l| l.effective_dir.clone())
        .or_else(|| configured.map(|root| root.to_string_lossy().into_owned()));
    let kind = if configured.is_some() {
        "Custom"
    } else {
        "Default"
    };
    let mut card = grouped_card(tokens);
    card = match &path {
        Some(path) => card.child(path_block(
            app,
            ("worktree-dir", 0),
            format!("New worktrees · {kind}"),
            path,
            tokens,
        )),
        None => card.child(note(
            if app.state.has_workspace() {
                "This project is not in a Git repository."
            } else {
                "Open a project to see where its worktrees go."
            },
            tokens.text_secondary,
        )),
    };
    if let Some(problem) = location.and_then(|l| l.problem.as_deref()) {
        card = card.child(row_divider(tokens)).child(note(
            format!(
                "Cannot be used: {}",
                app.state.shown(&sanitize_single_line(problem))
            ),
            tokens.warning,
        ));
    }
    let mut buttons = div().flex().flex_row().gap_2().child(
        option_pill(("worktree-choose", 0), "Choose folder", false, tokens)
            .on_click(cx.listener(|app, _ev, _w, cx| app.choose_worktree_root(cx))),
    );
    if configured.is_some() {
        buttons = buttons.child(
            option_pill(("worktree-reset", 0), "Reset", false, tokens).on_click(cx.listener(
                |app, _ev, _w, cx| {
                    app.remove_config_key("worktrees", "root", cx);
                },
            )),
        );
    }
    card = card.child(row_divider(tokens)).child(setting_row(
        app,
        "Location",
        Some("Applies to new worktrees in all projects. Existing worktrees stay where they are."),
        buttons,
        tokens,
    ));
    if let Some(current) = app.state.active_worktree_path.as_deref() {
        card = card.child(row_divider(tokens)).child(path_block(
            app,
            ("worktree-current", 0),
            "Worktree of this chat".to_string(),
            current,
            tokens,
        ));
    }
    card
}

/// A segmented choice between Review modes. `None` stands for the value of all projects.
fn comparison_control(
    id: &'static str,
    choices: &[(&str, Option<ReviewComparison>)],
    selected: Option<ReviewComparison>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
    save: fn(&mut ZealGuiApp, Option<ReviewComparison>) -> Option<ClientCommand>,
) -> gpui::Div {
    let mut group = segmented_group(tokens);
    for (index, (label, choice)) in choices.iter().copied().enumerate() {
        group = group.child(
            segment_pill((id, index), label, choice == selected, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    if let Some(command) = save(app, choice) {
                        app.send(command);
                    }
                    cx.notify();
                },
            )),
        );
    }
    group
}

fn review_card(app: &ZealGuiApp, tokens: &ThemeTokens, cx: &mut Context<ZealGuiApp>) -> gpui::Div {
    let settings = &app.state.settings;
    let global = &settings.parsed_config.review;
    let working = ("Working tree", Some(ReviewComparison::WorkingTree));
    let branch = ("Branch", Some(ReviewComparison::Branch));
    let mut card = grouped_card(tokens).child(setting_row(
        app,
        "Comparison",
        Some("What Review shows first: uncommitted changes, or a branch against its base."),
        comparison_control(
            "review-comparison",
            &[working, branch],
            Some(global.comparison),
            tokens,
            cx,
            |app, choice| {
                let literal = match choice? {
                    ReviewComparison::WorkingTree => "\"working_tree\"",
                    ReviewComparison::Branch => "\"branch\"",
                };
                app.state
                    .settings
                    .build_set_config_value_command("review", "comparison", literal)
            },
        ),
        tokens,
    ));
    let short = |base: &str| {
        let name = base
            .strip_prefix("refs/heads/")
            .or_else(|| base.strip_prefix("refs/remotes/"));
        sanitize_single_line(name.unwrap_or(base))
    };
    if let Some(base) = &global.base {
        card = card.child(row_divider(tokens)).child(note(
            format!("Base for all projects, from config.toml: {}", short(base)),
            tokens.text_secondary,
        ));
    }
    if !app.state.has_workspace() {
        return card.child(row_divider(tokens)).child(note(
            "Open a project to set its own comparison and base.",
            tokens.text_muted,
        ));
    }
    let project = settings.project_review(&app.state.workspace_root);
    let defaults = project.map(|(_, p)| p);
    card = card.child(row_divider(tokens)).child(setting_row(
        app,
        "This project",
        Some("Default follows the choice above."),
        comparison_control(
            "review-project-comparison",
            &[("Default", None), working, branch],
            defaults.and_then(|p| p.comparison),
            tokens,
            cx,
            |app, choice| {
                let root = app.state.workspace_root.clone();
                let settings = &mut app.state.settings;
                let mut defaults = settings
                    .project_review(&root)
                    .map(|(_, p)| p.clone())
                    .unwrap_or_default();
                defaults.comparison = choice;
                settings.build_set_project_review_command(&root, &defaults)
            },
        ),
        tokens,
    ));
    let base = match defaults.and_then(|p| p.base.as_deref()) {
        Some(base) => format!("{} for this project.", short(base)),
        None => match &global.base {
            Some(base) => format!("{}, as for all projects.", short(base)),
            None => "The repository's default branch.".to_string(),
        },
    };
    let help = format!("{base} Change it from the base menu in Review.");
    let mut control = div();
    if project.is_some() {
        control = control.child(
            option_pill(("review-project-reset", 0), "Reset", false, tokens).on_click(cx.listener(
                |app, _ev, _w, cx| {
                    let root = app.state.workspace_root.clone();
                    if let Some(command) = app
                        .state
                        .settings
                        .build_set_project_review_command(&root, &ReviewDefaults::default())
                    {
                        app.send(command);
                    }
                    cx.notify();
                },
            )),
        );
    }
    card.child(row_divider(tokens))
        .child(setting_row(app, "Base", Some(&help), control, tokens))
}

fn account_lines(account: &GitHubAccountSummary, now: i64) -> (String, String) {
    let read = if account.read_configured {
        let mut read = "Read token saved".to_string();
        if let Some(login) = &account.read_login {
            read.push_str(&format!(" · {login}"));
        }
        if let Some(at) = account.read_verified_at_unix {
            match format_relative_time(at, now).as_str() {
                "now" => read.push_str(" · checked just now"),
                age => read.push_str(&format!(" · checked {age} ago")),
            }
        }
        read
    } else {
        "No read token".to_string()
    };
    let write = if account.write_configured && account.identity_matched {
        "Write token saved"
    } else if account.write_configured {
        "Write paused (identity mismatch)"
    } else {
        "No write token"
    };
    (read, write.to_string())
}

fn accounts_card(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let settings = &app.state.settings;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |age| i64::try_from(age.as_secs()).unwrap_or(i64::MAX));
    let mut card = grouped_card(tokens);
    let mut has_content = false;

    if let Some(error) = &settings.github_error {
        card = card.child(note(
            app.state.shown(&sanitize_single_line(error)),
            tokens.danger,
        ));
        has_content = true;
    }

    if settings.github_accounts.is_empty() {
        if has_content {
            card = card.child(row_divider(tokens));
        }
        card = card.child(note("No GitHub accounts saved.", tokens.text_secondary));
    } else {
        for account in &settings.github_accounts {
            if has_content {
                card = card.child(row_divider(tokens));
            }
            let mut drawn = account.clone();
            drawn.read_login = drawn.read_login.map(|login| app.state.shown_name(&login));
            let (read, write) = account_lines(&drawn, now);
            let badge = if account.write_configured && !account.identity_matched {
                status_badge("Mismatch", tokens.warning, tokens.status_warning_bg)
            } else if account.read_configured {
                status_badge(
                    "Connected",
                    tokens.status_ready_text,
                    tokens.status_ready_bg,
                )
            } else {
                status_badge("No token", tokens.text_secondary, tokens.surface_subtle)
            };
            card = card.child(setting_row(
                app,
                app.state.shown_name(&sanitize_single_line(&account.label)),
                Some(&sanitize_single_line(&format!("{read} · {write}"))),
                badge,
                tokens,
            ));
            if let Some(error) = &account.last_error {
                card = card.child(note(
                    app.state.shown(&sanitize_single_line(error)),
                    tokens.warning,
                ));
            }
            has_content = true;
        }
    }

    let plugin_on = settings
        .parsed_config
        .plugins
        .get("github")
        .is_some_and(|plugin| plugin.enabled);
    let help = if plugin_on {
        "The GitHub plugin is enabled. Manage tokens and accounts in GitHub settings."
    } else {
        "The GitHub plugin is off. Pull request discovery requires it."
    };
    let controls = div()
        .flex()
        .items_center()
        .gap_2()
        .when(!plugin_on, |el| {
            el.child(status_badge(
                "Plugin off",
                tokens.warning,
                tokens.status_warning_bg,
            ))
        })
        .child(
            option_pill(("git-manage-accounts", 0), "Open GitHub", false, tokens).on_click(
                cx.listener(|app, _ev, _w, cx| {
                    app.select_settings_section(SettingsSection::GitHub, cx);
                }),
            ),
        );
    card.child(row_divider(tokens)).child(setting_row(
        app,
        "GitHub settings",
        Some(help),
        controls,
        tokens,
    ))
}

fn policy_control(
    index: usize,
    choice: &RepoPullDiscovery,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let mut group = segmented_group(tokens);
    for (offset, (label, policy)) in [
        ("Per chat", PullDiscoveryPolicy::PerChat),
        ("On", PullDiscoveryPolicy::On),
        ("Off", PullDiscoveryPolicy::Off),
    ]
    .into_iter()
    .enumerate()
    {
        let owner = choice.owner.clone();
        let repo = choice.repo.clone();
        group = group.child(
            segment_pill(
                ("pull-discovery", index * 3 + offset),
                label,
                choice.policy == policy,
                tokens,
            )
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.send(ClientCommand::SetRepoPullDiscovery {
                    owner: owner.clone(),
                    repo: repo.clone(),
                    policy,
                });
                cx.notify();
            })),
        );
    }
    group
}

fn discovery_card(
    app: &ZealGuiApp,
    preferences: Option<&GitPreferences>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let mut card = grouped_card(tokens)
        .child(note(
            "When on, Zeal sends the repository name and the current branch name to GitHub to find \
             matching pull requests, in every chat of this repository. Read-only.",
            tokens.text_secondary,
        ))
        .child(row_divider(tokens));
    let Some(preferences) = preferences else {
        return if app.state.has_workspace() {
            card.child(
                div().px_4().py_2p5().child(
                    super::super::Loading::inline(
                        "Loading…",
                        tokens,
                        app.state.appearance.reduced_motion,
                    )
                    .key("settings-git-prefs"),
                ),
            )
        } else {
            card.child(note(
                "Open a project to choose for its repository.",
                tokens.text_muted,
            ))
        };
    };
    let origin = preferences.origin.as_ref();
    match origin {
        Some((owner, repo)) => {
            let current = RepoPullDiscovery {
                owner: owner.clone(),
                repo: repo.clone(),
                policy: preferences.policy(owner, repo),
            };
            card = card.child(setting_row(
                app,
                app.state
                    .shown_name(&sanitize_single_line(&format!("{owner}/{repo}"))),
                Some("Repository of this project."),
                policy_control(0, &current, tokens, cx),
                tokens,
            ));
        }
        None => {
            card = card.child(note(
                "This project has no GitHub remote.",
                tokens.text_secondary,
            ));
        }
    }
    let others = preferences.repos.iter().filter(|choice| {
        !origin.is_some_and(|(owner, repo)| {
            choice.owner.eq_ignore_ascii_case(owner) && choice.repo.eq_ignore_ascii_case(repo)
        })
    });
    for (index, choice) in others.enumerate() {
        card = card.child(row_divider(tokens)).child(setting_row(
            app,
            app.state.shown_name(&sanitize_single_line(&format!(
                "{}/{}",
                choice.owner, choice.repo
            ))),
            None,
            policy_control(index + 1, choice, tokens, cx),
            tokens,
        ));
    }
    card
}
