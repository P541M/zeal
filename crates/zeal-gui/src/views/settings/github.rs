use super::{
    danger_pill, empty_card_row, empty_filter_card_row, extension_page_header, group_label,
    grouped_card, option_pill, row_divider, status_badge,
};
use crate::actions::sanitize_single_line;
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::{
    SettingsFocus, github_account_matches_filter, github_setting_matches_filter,
};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::ZealGuiApp;
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::{ClientCommand, GitHubCredentialRole, GitHubTokenInput};

const GH_READ_TITLE: &str = "Read-only token (checks, logs, discussion)";
const GH_READ_DESC: &str =
    "Grant: Pull requests (read), Checks (read), Actions (read). Stored outside MCP/LLM keys.";
const GH_WRITE_TITLE: &str = "Write token (optional, separate credential)";
const GH_WRITE_DESC: &str = "Grant: Pull requests (write) for selected repos only. Must match read identity and use a distinct token.";
const GH_REPO_TITLE: &str = "Repository write allowlist (owner/repo)";
const GH_REPO_DESC: &str = "Paste owner/repo to grant create, update, or merge on that repository.";

pub(super) fn render_github_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let accounts = &settings.github_accounts;
    let query = settings.github_search.trim();
    let filtering = !query.is_empty();
    let read_len = settings.github_read_token_draft.as_str().chars().count();
    let write_len = settings.github_write_token_draft.as_str().chars().count();
    let repo_draft = settings.github_repo_draft.trim().to_string();
    let account_id = if settings.github_account_id_draft.trim().is_empty() {
        "primary".to_string()
    } else {
        settings.github_account_id_draft.trim().to_string()
    };
    let origin_slug = app
        .state
        .pull_origin
        .as_ref()
        .map(|(owner, repo)| format!("{owner}/{repo}"));

    let filtered_accounts: Vec<_> = accounts
        .iter()
        .enumerate()
        .filter(|(_, account)| github_account_matches_filter(account, query))
        .collect();

    let mut list_card = grouped_card(tokens);
    if accounts.is_empty() && !filtering {
        list_card = list_card.child(empty_card_row(
            Icon::GitBranch,
            "No GitHub review accounts configured",
            Some(
                "Existing PR cards need no new credentials, and chatting is never blocked by GitHub setup.",
            ),
            tokens,
        ));
    } else {
        for (pos, (idx, account)) in filtered_accounts.iter().copied().enumerate() {
            if pos > 0 {
                list_card = list_card.child(row_divider(tokens));
            }
            let (conn_label, conn_fg, conn_bg) = if account.disconnected {
                ("Disconnected", tokens.warning, tokens.status_warning_bg)
            } else if account.read_configured {
                (
                    "Connected",
                    tokens.status_ready_text,
                    tokens.status_ready_bg,
                )
            } else {
                (
                    "Not configured",
                    tokens.text_secondary,
                    tokens.surface_subtle,
                )
            };

            let (read_badge, read_fg, read_bg) = if account.read_configured {
                let login = account
                    .read_login
                    .as_deref()
                    .map(|login| app.state.shown_name(&sanitize_single_line(login)))
                    .unwrap_or_else(|| "unknown".to_string());
                (
                    format!("Read: @{login}"),
                    tokens.status_ready_text,
                    tokens.status_ready_bg,
                )
            } else if account.disconnected {
                (
                    "Read: signed out".to_string(),
                    tokens.warning,
                    tokens.status_warning_bg,
                )
            } else {
                (
                    "Read: not set".to_string(),
                    tokens.text_secondary,
                    tokens.surface_subtle,
                )
            };

            let (write_badge, write_fg, write_bg) =
                if account.write_configured && account.identity_matched {
                    let login = account
                        .write_login
                        .as_deref()
                        .map(|login| app.state.shown_name(&sanitize_single_line(login)))
                        .unwrap_or_else(|| "unknown".to_string());
                    (
                        format!("Write: @{login}"),
                        tokens.status_ready_text,
                        tokens.status_ready_bg,
                    )
                } else if account.write_configured {
                    (
                        "Write: identity mismatch".to_string(),
                        tokens.danger,
                        tokens.status_danger_bg,
                    )
                } else {
                    (
                        "Write: disabled".to_string(),
                        tokens.text_secondary,
                        tokens.surface_subtle,
                    )
                };

            let repos_text = if account.write_repos.is_empty() {
                "No write repositories granted".to_string()
            } else {
                format!(
                    "Allowed write repos: {}",
                    account
                        .write_repos
                        .iter()
                        .map(|r| app.state.shown_name(&sanitize_single_line(r)))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            let aid_disable = account.account_id.clone();
            let aid_forget = account.account_id.clone();
            let aid_grant = account.account_id.clone();
            let aid_revoke = account.account_id.clone();
            let existing_repos = account.write_repos.clone();
            let can_add_repo = !repo_draft.is_empty();
            let repo_to_add = repo_draft.clone();
            let origin_for_btn = origin_slug.clone();
            let repos_for_origin = account.write_repos.clone();
            let aid_origin = account.account_id.clone();

            list_card = list_card.child(
                div()
                    .px(px(14.0))
                    .py(px(12.0))
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_start()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(200.0))
                                    .flex()
                                    .items_start()
                                    .gap_2p5()
                                    .child(div().pt(px(2.0)).flex_shrink_0().child(lucide_icon(
                                        Icon::GitBranch,
                                        14.0,
                                        tokens.text_secondary,
                                    )))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .text_size(px(font_size::BASE))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(ThemeTokens::color(
                                                                tokens.text_primary,
                                                            ))
                                                            .child(app.state.shown_name(
                                                                &sanitize_single_line(
                                                                    &account.label,
                                                                ),
                                                            )),
                                                    )
                                                    .child(status_badge(
                                                        conn_label, conn_fg, conn_bg,
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(status_badge(
                                                        read_badge, read_fg, read_bg,
                                                    ))
                                                    .child(status_badge(
                                                        write_badge,
                                                        write_fg,
                                                        write_bg,
                                                    ))
                                                    .when(
                                                        account.read_configured
                                                            && account.write_configured
                                                            && account.identity_matched,
                                                        |row| {
                                                            row.child(status_badge(
                                                                "Identity matched",
                                                                tokens.status_ready_text,
                                                                tokens.status_ready_bg,
                                                            ))
                                                        },
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_secondary,
                                                    ))
                                                    .child(repos_text),
                                            )
                                            .when_some(
                                                account.last_error.as_deref(),
                                                |col, err| {
                                                    col.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(ThemeTokens::color(
                                                                tokens.danger,
                                                            ))
                                                            .child(
                                                                app.state.shown(
                                                                    &sanitize_single_line(err),
                                                                ),
                                                            ),
                                                    )
                                                },
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .when(account.write_configured, |row| {
                                        row.child(
                                            option_pill(
                                                ("gh-disable-write", idx),
                                                "Disable write",
                                                false,
                                                tokens,
                                            )
                                            .on_click(
                                                cx.listener(move |app, _ev, _w, cx| {
                                                    app.state.settings.github_saving = true;
                                                    app.send(ClientCommand::ForgetGitHubAccount {
                                                        account_id: aid_disable.clone(),
                                                        role: Some(GitHubCredentialRole::Write),
                                                    });
                                                    cx.notify();
                                                }),
                                            ),
                                        )
                                    })
                                    .child(
                                        danger_pill(("gh-forget-account", idx), "Forget", tokens)
                                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                app.state.settings.github_saving = true;
                                                app.send(ClientCommand::ForgetGitHubAccount {
                                                    account_id: aid_forget.clone(),
                                                    role: None,
                                                });
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .when_some(origin_for_btn, |row, slug| {
                                let lower = slug.to_ascii_lowercase();
                                let already = repos_for_origin.iter().any(|r| r == &lower);
                                if already {
                                    row
                                } else {
                                    let mut next = repos_for_origin.clone();
                                    next.push(lower);
                                    row.child(
                                        option_pill(
                                            ("gh-grant-origin", idx),
                                            &format!("Grant {}", app.state.shown_name(&slug)),
                                            false,
                                            tokens,
                                        )
                                        .on_click(
                                            cx.listener(move |app, _ev, _w, cx| {
                                                app.state.settings.github_saving = true;
                                                app.send(ClientCommand::SetGitHubWriteRepos {
                                                    account_id: aid_origin.clone(),
                                                    repos: next.clone(),
                                                });
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                }
                            })
                            .when(can_add_repo, |row| {
                                let mut next = existing_repos.clone();
                                next.push(repo_to_add);
                                row.child(
                                    option_pill(("gh-grant-draft", idx), "Add repo", true, tokens)
                                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                                            app.state.settings.github_saving = true;
                                            app.state.settings.github_repo_draft.clear();
                                            app.send(ClientCommand::SetGitHubWriteRepos {
                                                account_id: aid_grant.clone(),
                                                repos: next.clone(),
                                            });
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(!account.write_repos.is_empty(), |row| {
                                row.child(
                                    option_pill(("gh-revoke-repos", idx), "Revoke", false, tokens)
                                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                                            app.state.settings.github_saving = true;
                                            app.send(ClientCommand::SetGitHubWriteRepos {
                                                account_id: aid_revoke.clone(),
                                                repos: Vec::new(),
                                            });
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            );
        }
    }

    let aid_read = account_id.clone();
    let aid_write = account_id.clone();
    let show_read_row = github_setting_matches_filter(GH_READ_TITLE, GH_READ_DESC, query);
    let show_write_row = github_setting_matches_filter(GH_WRITE_TITLE, GH_WRITE_DESC, query);
    let show_repo_row = github_setting_matches_filter(GH_REPO_TITLE, GH_REPO_DESC, query);
    let mut setup_rows = Vec::new();
    if show_read_row {
        setup_rows.push(
            div()
                .px(px(14.0))
                .py(px(12.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(GH_READ_TITLE),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(if read_len == 0 {
                                    GH_READ_DESC.to_string()
                                } else {
                                    format!("Masked draft ready ({read_len} chars)")
                                }),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            option_pill(("gh-paste-read", 0), "Paste token", false, tokens)
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    if let Some(text) =
                                        cx.read_from_clipboard().and_then(|item| item.text())
                                    {
                                        *app.state
                                            .settings
                                            .github_read_token_draft
                                            .as_mut_string() = text.trim().to_string();
                                        cx.notify();
                                    }
                                })),
                        )
                        .when(read_len > 0, |row| {
                            row.child(
                                option_pill(("gh-clear-read", 0), "Clear", false, tokens).on_click(
                                    cx.listener(|app, _ev, _w, cx| {
                                        app.state
                                            .settings
                                            .github_read_token_draft
                                            .as_mut_string()
                                            .clear();
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                option_pill(("gh-save-read", 0), "Verify read", true, tokens)
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        let raw = std::mem::take(
                                            app.state
                                                .settings
                                                .github_read_token_draft
                                                .as_mut_string(),
                                        );
                                        app.state.settings.github_saving = true;
                                        app.send(ClientCommand::ConfigureGitHubAccount {
                                            account_id: aid_read.clone(),
                                            label: Some(aid_read.clone()),
                                            role: GitHubCredentialRole::Read,
                                            token: GitHubTokenInput::new(raw),
                                        });
                                        cx.notify();
                                    })),
                            )
                        }),
                ),
        );
    }
    if show_write_row {
        setup_rows.push(
            div()
                .px(px(14.0))
                .py(px(12.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(GH_WRITE_TITLE),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(if write_len == 0 {
                                    GH_WRITE_DESC.to_string()
                                } else {
                                    format!("Masked draft ready ({write_len} chars)")
                                }),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            option_pill(("gh-paste-write", 0), "Paste token", false, tokens)
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    if let Some(text) =
                                        cx.read_from_clipboard().and_then(|item| item.text())
                                    {
                                        *app.state
                                            .settings
                                            .github_write_token_draft
                                            .as_mut_string() = text.trim().to_string();
                                        cx.notify();
                                    }
                                })),
                        )
                        .when(write_len > 0, |row| {
                            row.child(
                                option_pill(("gh-clear-write", 0), "Clear", false, tokens)
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state
                                            .settings
                                            .github_write_token_draft
                                            .as_mut_string()
                                            .clear();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                option_pill(("gh-save-write", 0), "Verify write", true, tokens)
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        let raw = std::mem::take(
                                            app.state
                                                .settings
                                                .github_write_token_draft
                                                .as_mut_string(),
                                        );
                                        app.state.settings.github_saving = true;
                                        app.send(ClientCommand::ConfigureGitHubAccount {
                                            account_id: aid_write.clone(),
                                            label: Some(aid_write.clone()),
                                            role: GitHubCredentialRole::Write,
                                            token: GitHubTokenInput::new(raw),
                                        });
                                        cx.notify();
                                    })),
                            )
                        }),
                ),
        );
    }
    if show_repo_row {
        setup_rows.push(
            div()
                .px(px(14.0))
                .py(px(12.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(GH_REPO_TITLE),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(if repo_draft.is_empty() {
                                    GH_REPO_DESC.to_string()
                                } else {
                                    format!("Ready to add: {}", sanitize_single_line(&repo_draft))
                                }),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            option_pill(("gh-paste-repo", 0), "Paste repo", false, tokens)
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    if let Some(text) =
                                        cx.read_from_clipboard().and_then(|item| item.text())
                                    {
                                        app.state.settings.github_repo_draft =
                                            text.trim().to_string();
                                        cx.notify();
                                    }
                                })),
                        )
                        .when(!repo_draft.is_empty(), |row| {
                            row.child(
                                option_pill(("gh-clear-repo", 0), "Clear", false, tokens).on_click(
                                    cx.listener(|app, _ev, _w, cx| {
                                        app.state.settings.github_repo_draft.clear();
                                        cx.notify();
                                    }),
                                ),
                            )
                        }),
                ),
        );
    }
    let has_setup_rows = !setup_rows.is_empty();
    let mut setup_card = grouped_card(tokens);
    for (pos, row) in setup_rows.into_iter().enumerate() {
        if pos > 0 {
            setup_card = setup_card.child(row_divider(tokens));
        }
        setup_card = setup_card.child(row);
    }

    let show_accounts_section = !filtering || !filtered_accounts.is_empty();
    let show_setup_section = !filtering || has_setup_rows;
    let nothing_matched = filtering && filtered_accounts.is_empty() && !has_setup_rows;

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(extension_page_header(
            app,
            "GitHub",
            "Review and pull request account credentials, kept separate from general plugins and LLM provider keys.",
            None,
            "github-search-input",
            &settings.github_search,
            "Filter accounts, repositories, or settings…",
            SettingsFocus::GitHubSearch,
            tokens,
            cx,
        ))
        .when_some(settings.github_error.as_deref(), |col, err| {
            col.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(px(radius::CONTROL))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.danger))
                    .bg(ThemeTokens::color(tokens.status_danger_bg))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.danger))
                    .child(app.state.shown(&sanitize_single_line(err))),
            )
        })
        .when(nothing_matched, |col| {
            col.child(grouped_card(tokens).child(empty_filter_card_row(
                "github-filter-clear",
                "No matching GitHub accounts or settings",
                "Try filtering by account label, status, repository, or setting name.",
                SettingsFocus::GitHubSearch,
                tokens,
                cx,
            )))
        })
        .when(show_accounts_section, |col| {
            col.child(group_label("Account status", tokens))
                .child(list_card)
        })
        .when(show_setup_section, |col| {
            col.child(group_label("Configure review credentials", tokens))
                .child(setup_card)
        })
        .child(
            div()
                .px(px(16.0))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(
                    "Stored only in your OS keychain (separate from MCP and LLM provider keys). Project .zeal/config.toml cannot supply hosts, tokens, or write grants. First chat and PR cards work without configuring these credentials.",
                ),
        )
}
