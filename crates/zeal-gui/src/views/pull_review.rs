//! Right-pane GitHub Pull Request Review view (Checks, Discussion, Prepare PR placeholder).
//!
//! Renders untrusted remote text strictly as plain sanitized text and opens only
//! validated `https://github.com/` URLs.

use crate::actions::{sanitize_single_line, sanitize_untrusted_text};
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::SettingsSection;
use crate::state::{
    PullDraftField, PullReviewState, ReviewChecksPageState, ReviewDiscussionPageState,
};
use crate::theme::{ThemeTokens, font_size, radius, space};
use crate::views::right_pane::middle_elide;
use crate::views::{ZealGuiApp, text_tooltip};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::{
    CheckRunDetail, FeedbackSourceId, IssueComment, LegacyStatusDetail, PendingPullPreview,
    PullIntent, PullMergeMethod, PullMutationOutcome, PullSource, RequestedReviewer, ReviewComment,
    ReviewFailureKind, ReviewSection, ReviewThread, SubmittedReview, WorkflowJobDetail,
};

fn safe_github_url(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    if trimmed.starts_with("https://github.com/")
        && !trimmed.chars().any(char::is_control)
        && !trimmed.contains(char::is_whitespace)
    {
        Some(trimmed)
    } else {
        None
    }
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

fn failure_label(kind: &ReviewFailureKind) -> String {
    match kind {
        ReviewFailureKind::Empty => "No items yet".to_string(),
        ReviewFailureKind::Partial => "Partial results".to_string(),
        ReviewFailureKind::Stale => "Stale data".to_string(),
        ReviewFailureKind::RateLimited {
            retry_after_unix: Some(ts),
        } => format!("Rate limited · retry after unix {ts}"),
        ReviewFailureKind::RateLimited {
            retry_after_unix: None,
        } => "Rate limited".to_string(),
        ReviewFailureKind::Unavailable => "Unavailable".to_string(),
        ReviewFailureKind::SignedOut => "Signed out".to_string(),
        ReviewFailureKind::PermissionDenied => "Permission denied".to_string(),
        ReviewFailureKind::InvalidTarget => "Invalid pull request target".to_string(),
    }
}

fn check_status_presentation(
    status: &str,
    conclusion: Option<&str>,
    tokens: &ThemeTokens,
) -> (Icon, String, u32) {
    match (status, conclusion) {
        (_, Some("success")) => (Icon::Check, "Passed".to_string(), tokens.status_ready_text),
        (_, Some("failure" | "timed_out" | "action_required" | "startup_failure")) => (
            Icon::TriangleExclamationPoint,
            sanitize_single_line(conclusion.unwrap_or("Failed")),
            tokens.danger,
        ),
        (_, Some("cancelled")) => (Icon::X, "Cancelled".to_string(), tokens.text_secondary),
        (_, Some("skipped" | "neutral")) => (
            Icon::Minus,
            sanitize_single_line(conclusion.unwrap_or("Skipped")),
            tokens.text_secondary,
        ),
        ("queued" | "in_progress" | "waiting" | "pending" | "requested", _) => {
            (Icon::Clock, "Running".to_string(), tokens.warning)
        }
        _ => {
            let label = conclusion.filter(|s| !s.is_empty()).unwrap_or(status);
            let label = if label.is_empty() {
                "Unknown".to_string()
            } else {
                sanitize_single_line(label)
            };
            (Icon::Activity, label, tokens.text_secondary)
        }
    }
}

fn legacy_status_presentation(state: &str, tokens: &ThemeTokens) -> (Icon, &'static str, u32) {
    match state {
        "success" => (Icon::Check, "Passed", tokens.status_ready_text),
        "failure" | "error" => (Icon::TriangleExclamationPoint, "Failed", tokens.danger),
        "pending" => (Icon::Clock, "Pending", tokens.warning),
        _ => (Icon::Activity, "Unknown", tokens.text_secondary),
    }
}

fn review_decision_presentation(
    state: &str,
    dismissed: bool,
    tokens: &ThemeTokens,
) -> (Icon, String, u32) {
    if dismissed || state.eq_ignore_ascii_case("DISMISSED") {
        return (Icon::X, "Dismissed".to_string(), tokens.text_secondary);
    }
    match state.to_ascii_uppercase().as_str() {
        "APPROVED" => (
            Icon::Check,
            "Approved".to_string(),
            tokens.status_ready_text,
        ),
        "CHANGES_REQUESTED" => (
            Icon::TriangleExclamationPoint,
            "Changes requested".to_string(),
            tokens.danger,
        ),
        "COMMENTED" => (
            Icon::FileText,
            "Commented".to_string(),
            tokens.text_secondary,
        ),
        "PENDING" => (Icon::Clock, "Pending".to_string(), tokens.warning),
        _ => (
            Icon::FileText,
            sanitize_single_line(state),
            tokens.text_secondary,
        ),
    }
}

fn action_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<String>,
    primary: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    div()
        .id(id)
        .cursor_pointer()
        .px(px(space::SM))
        .py(px(space::XS))
        .rounded(px(radius::CONTROL))
        .border_1()
        .border_color(ThemeTokens::color(if primary {
            tokens.accent
        } else {
            tokens.border_subtle
        }))
        .bg(ThemeTokens::color(if primary {
            tokens.accent_soft
        } else {
            tokens.surface_button_secondary
        }))
        .hover(|s| {
            s.bg(ThemeTokens::color(if primary {
                tokens.accent_soft
            } else {
                tokens.surface_button_secondary_hover
            }))
        })
        .text_size(px(font_size::TRIGGER))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(if primary {
            tokens.accent_text
        } else {
            tokens.text_primary
        }))
        .child(label)
}

fn open_github_link_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<String>,
    url: &str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<gpui::AnyElement> {
    let safe = safe_github_url(url)?.to_string();
    let (tip, tip_tokens, app) = (safe.clone(), *tokens, cx.entity());
    Some(
        action_button(id, label, false, tokens)
            .tooltip(move |window, cx| {
                let tip = app.read(cx).state.shown(&tip);
                text_tooltip(tip, &tip_tokens)(window, cx)
            })
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.open_web_link(&safe, cx);
            }))
            .into_any_element(),
    )
}

fn section_heading(label: &'static str, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .text_size(px(font_size::SECTION_HEADER))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child(label)
}

fn feedback_toggle_button(
    id: impl Into<gpui::ElementId>,
    selected: bool,
    source: FeedbackSourceId,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::AnyElement {
    let icon = if selected { Icon::Check } else { Icon::Plus };
    let label = if selected { "Selected" } else { "Select" };
    let fg = if selected {
        tokens.accent_text
    } else {
        tokens.text_secondary
    };
    div()
        .id(id)
        .cursor_pointer()
        .flex_shrink_0()
        .px(px(space::XS))
        .py(px(2.0))
        .rounded(px(radius::CONTROL))
        .border_1()
        .border_color(ThemeTokens::color(if selected {
            tokens.accent
        } else {
            tokens.border_subtle
        }))
        .bg(ThemeTokens::color(if selected {
            tokens.accent_soft
        } else {
            tokens.surface_button_secondary
        }))
        .hover(|s| {
            s.bg(ThemeTokens::color(if selected {
                tokens.accent_soft
            } else {
                tokens.surface_button_secondary_hover
            }))
        })
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(font_size::CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(fg))
        .tooltip(text_tooltip(
            if selected {
                "Remove from feedback preview"
            } else {
                "Select for feedback preview (does not send yet)"
            },
            tokens,
        ))
        .child(lucide_icon(icon, 11.0, fg))
        .child(label)
        .on_click(cx.listener(move |app, _ev, _w, cx| {
            app.toggle_feedback_source(source.clone(), cx);
        }))
        .into_any_element()
}

fn render_feedback_bar(
    review: &PullReviewState,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let count = review.selected_feedback.len();
    div()
        .id("pull-feedback-bar")
        .flex_shrink_0()
        .px(px(space::MD))
        .py(px(space::SM))
        .border_t_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(space::SM))
        .child(if count > 0 {
            div()
                .text_size(px(font_size::TRIGGER))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(format!("{count} selected for feedback"))
        } else {
            div()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.status_ready_text))
                .child(review.feedback.sent_notice.clone().unwrap_or_default())
        })
        .when(count > 0, |el| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::XS))
                    .child(
                        action_button("pull-feedback-clear", "Clear", false, tokens).on_click(
                            cx.listener(|app, _ev, _w, cx| {
                                app.clear_feedback_selection(cx);
                            }),
                        ),
                    )
                    .child(
                        action_button(
                            "pull-feedback-preview-btn",
                            format!("Preview feedback ({count})"),
                            true,
                            tokens,
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.request_feedback_preview(cx);
                        })),
                    ),
            )
        })
}

fn render_feedback_preview_panel(
    review: &PullReviewState,
    mono_family: &'static str,
    reduced: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let fb = &review.feedback;
    let count = review.selected_feedback.len();

    let mut panel = div()
        .id("pull-feedback-preview-panel")
        .flex_shrink_0()
        .max_h(px(360.0))
        .border_t_1()
        .border_color(ThemeTokens::color(tokens.border_focus))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .p(px(space::MD))
        .flex()
        .flex_col()
        .gap(px(space::SM))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(format!("Preview feedback ({count})")),
                )
                .child(
                    action_button("pull-feedback-cancel-top", "Cancel", false, tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            app.cancel_feedback_preview(cx);
                        }),
                    ),
                ),
        );

    if fb.loading {
        panel = panel.child(
            super::Loading::inline("Preparing bounded excerpt…", tokens, reduced)
                .key("pull-feedback-preview"),
        );
    }

    if let Some(err) = fb.error.as_deref() {
        panel = panel.child(
            div()
                .rounded(px(radius::CONTROL))
                .bg(ThemeTokens::color(tokens.status_warning_bg))
                .border_1()
                .border_color(ThemeTokens::color(tokens.warning))
                .p(px(space::SM))
                .flex()
                .items_center()
                .gap(px(space::XS))
                .child(lucide_icon(
                    Icon::TriangleExclamationPoint,
                    13.0,
                    tokens.warning,
                ))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(sanitize_untrusted_text(err)),
                ),
        );
    }

    if let Some(preview) = &fb.preview {
        let model_part = preview
            .destination_model
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .map(|m| format!(" ({})", sanitize_single_line(m)))
            .unwrap_or_default();
        let dest = format!(
            "Session {} · {}{model_part}",
            sanitize_single_line(&preview.destination_session_id),
            preview.destination_backend.as_str()
        );
        let sources_text = preview
            .source_labels
            .iter()
            .map(|l| sanitize_single_line(l))
            .collect::<Vec<_>>()
            .join(" · ");

        panel = panel
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(format!("Destination: {dest}")),
                    )
                    .when(!sources_text.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(format!("Sources: {sources_text}")),
                        )
                    })
                    .when(preview.truncated, |el| {
                        el.child(
                            div()
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Excerpt truncated to safe size/line limits."),
                        )
                    }),
            )
            .child(
                div()
                    .id("pull-feedback-quoted-scroll")
                    .flex_1()
                    .min_h(px(64.0))
                    .max_h(px(160.0))
                    .overflow_y_scroll()
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.surface_canvas))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_subtle))
                    .p(px(space::SM))
                    .font_family(mono_family)
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.terminal_fg))
                    .child(sanitize_untrusted_text(&preview.quoted_text)),
            )
            .child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(sanitize_untrusted_text(&preview.disclosure)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::SM))
                    .child(
                        action_button(
                            "pull-feedback-send",
                            if fb.sending {
                                "Sending…"
                            } else {
                                "Send to agent"
                            },
                            true,
                            tokens,
                        )
                        .when(!fb.sending, |el| {
                            el.on_click(cx.listener(|app, _ev, _w, cx| {
                                app.send_feedback_preview(cx);
                            }))
                        }),
                    )
                    .child(
                        action_button("pull-feedback-cancel", "Cancel", false, tokens).when(
                            !fb.sending,
                            |el| {
                                el.on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.cancel_feedback_preview(cx);
                                }))
                            },
                        ),
                    ),
            );
    }

    panel
}

/// Renders the GitHub Pull Request Review view inside the existing Right Pane.
pub(crate) fn render_pull_review(
    app: &ZealGuiApp,
    _width: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let Some(mut review) = app.state.active_review().cloned() else {
        return div().flex_1().into_any_element();
    };
    if app.state.privacy_mode() {
        crate::privacy::mask_review_messages(&mut review);
    }
    let mono_family = app.state.appearance.mono_font_family();

    let branch_pair = review.target.as_ref().and_then(|t| {
        app.state
            .pulls
            .iter()
            .find(|r| r.link.key.identity_key() == t.pull.identity_key())
            .and_then(|r| r.metadata.as_ref())
            .filter(|m| !m.head_branch.is_empty() || !m.base_branch.is_empty())
            .map(|m| {
                format!(
                    "{} → {}",
                    sanitize_single_line(&m.head_branch),
                    sanitize_single_line(&m.base_branch)
                )
            })
    });
    let fallback_url = review
        .target
        .as_ref()
        .map(|t| t.pull.canonical_url())
        .or_else(|| match review.active_section {
            ReviewSection::Checks => review.checks.safe_url.clone(),
            ReviewSection::Discussion => review.discussion.safe_url.clone(),
        });

    let reduced = app.state.appearance.reduced_motion;
    let header = render_header(
        &review,
        (branch_pair.as_deref(), fallback_url.as_deref()),
        mono_family,
        app.state.privacy_mode(),
        reduced,
        tokens,
        cx,
    );

    let confirmation_panel = review
        .mutation
        .preview
        .as_ref()
        .map(|p| render_pull_mutation_confirm_panel(&review, p, mono_family, tokens, cx));
    let outcome_banner = if review.mutation.preview.is_none() {
        review
            .mutation
            .last_outcome
            .as_ref()
            .map(|o| render_pull_mutation_outcome_banner(&review, o, tokens, cx))
    } else {
        None
    };

    if review.draft_mode {
        return div()
            .id("pull-review-pane")
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .when_some(outcome_banner, |el, b| el.child(b))
            .when_some(confirmation_panel, |el, p| el.child(p))
            .child(render_draft_view(
                &review,
                mono_family,
                app.state.privacy_mode(),
                reduced,
                tokens,
                cx,
            ))
            .into_any_element();
    }

    let tabs = render_section_tabs(&review, tokens, cx);
    let merge_bar = if !review.disconnected && !review.unlinked && review.target.is_some() {
        Some(render_merge_bar(&review, reduced, tokens, cx))
    } else {
        None
    };
    let body_content = if review.disconnected {
        render_disconnected_state(
            &review,
            fallback_url.as_deref(),
            app.state.privacy_mode(),
            tokens,
            cx,
        )
        .into_any_element()
    } else if review.unlinked {
        render_unlinked_state(fallback_url.as_deref(), tokens, cx).into_any_element()
    } else if review.account_id.is_none() {
        render_no_account_state(fallback_url.as_deref(), tokens, cx).into_any_element()
    } else {
        match review.active_section {
            ReviewSection::Checks => {
                render_checks_section(&review, &review.checks, mono_family, reduced, tokens, cx)
                    .into_any_element()
            }
            ReviewSection::Discussion => render_discussion_section(
                &review,
                &review.discussion,
                mono_family,
                reduced,
                tokens,
                cx,
            )
            .into_any_element(),
        }
    };

    let body = div()
        .id("pull-review-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p(px(space::MD))
        .flex()
        .flex_col()
        .gap(px(space::MD))
        .child(body_content);

    let show_feedback_footer = !review.draft_mode && !review.disconnected && !review.unlinked;
    let footer = if show_feedback_footer && review.feedback.open {
        Some(
            render_feedback_preview_panel(&review, mono_family, reduced, tokens, cx)
                .into_any_element(),
        )
    } else if show_feedback_footer
        && (!review.selected_feedback.is_empty() || review.feedback.sent_notice.is_some())
    {
        Some(render_feedback_bar(&review, tokens, cx).into_any_element())
    } else {
        None
    };

    div()
        .id("pull-review-pane")
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(header)
        .when_some(outcome_banner, |el, b| el.child(b))
        .when_some(confirmation_panel, |el, p| el.child(p))
        .when_some(merge_bar, |el, m| el.child(m))
        .child(tabs)
        .child(body)
        .when_some(footer, |el, f| el.child(f))
        .into_any_element()
}

fn render_header(
    review: &PullReviewState,
    (branch_pair, fallback_url): (Option<&str>, Option<&str>),
    mono_family: &'static str,
    private: bool,
    reduced: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let shown_name = |name: &str| {
        if private {
            crate::privacy::HIDDEN.to_string()
        } else {
            sanitize_single_line(name)
        }
    };
    let title = if review.draft_mode {
        if let Some(ref pull) = review.draft.existing_pull {
            format!(
                "Edit PR · {}/{} #{}",
                shown_name(&pull.owner),
                shown_name(&pull.repo),
                pull.number
            )
        } else {
            "Prepare PR".to_string()
        }
    } else if let Some(target) = &review.target {
        format!(
            "{}/{} #{}",
            shown_name(&target.pull.owner),
            shown_name(&target.pull.repo),
            target.pull.number
        )
    } else {
        "Pull Request Review".to_string()
    };
    let full_title = title.clone();

    let account_label = if review.disconnected {
        review
            .account_label
            .as_deref()
            .map(|l| format!("{} · Disconnected", shown_name(l)))
            .unwrap_or_else(|| "Disconnected".to_string())
    } else {
        review
            .account_label
            .as_deref()
            .map(shown_name)
            .unwrap_or_else(|| "No account".to_string())
    };

    let freshness = if review.draft_mode {
        "Draft".to_string()
    } else if review.disconnected {
        "Reconnect required".to_string()
    } else if review.unlinked {
        "Unlinked".to_string()
    } else {
        let active_loading = match review.active_section {
            ReviewSection::Checks => review.checks.loading,
            ReviewSection::Discussion => review.discussion.loading,
        };
        let active_fetched = match review.active_section {
            ReviewSection::Checks => review.checks.fetched_at_unix,
            ReviewSection::Discussion => review.discussion.fetched_at_unix,
        };
        let active_failure = match review.active_section {
            ReviewSection::Checks => review.checks.failure.as_ref(),
            ReviewSection::Discussion => review.discussion.failure.as_ref(),
        };
        if active_loading {
            "Loading…".to_string()
        } else if matches!(active_failure, Some(ReviewFailureKind::Stale)) {
            "Stale".to_string()
        } else if let Some(ts) = active_fetched {
            format!("Updated unix {ts}")
        } else {
            "Not loaded".to_string()
        }
    };

    div()
        .id("pull-review-header")
        .flex_shrink_0()
        .px(px(space::MD))
        .py(px(space::SM))
        .border_b_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .flex()
        .flex_col()
        .gap(px(space::XS))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .id("pull-review-back")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .size(px(26.0))
                                .rounded(px(radius::CONTROL))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .tooltip(text_tooltip("Back (Esc)", tokens))
                                .child(lucide_icon(Icon::ArrowLeft, 14.0, tokens.text_primary))
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.close_pull_review(cx);
                                })),
                        )
                        .child(
                            div()
                                .id("pull-review-title")
                                .min_w_0()
                                .truncate()
                                .font_family(mono_family)
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .tooltip(text_tooltip(full_title, tokens))
                                .child(title),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .when(
                            !review.draft_mode && !review.unlinked && review.target.is_some(),
                            |el| {
                                el.child(
                                    action_button(
                                        "pull-review-edit-pr",
                                        "Edit PR",
                                        false,
                                        tokens,
                                    )
                                    .tooltip(text_tooltip(
                                        "Edit PR title and description (no write credentials needed to draft)",
                                        tokens,
                                    ))
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.open_edit_pull_draft(cx);
                                    })),
                                )
                            },
                        )
                        .when(
                            !review.draft_mode && !review.unlinked && review.account_id.is_some(),
                            |el| {
                                el.child(
                                    div()
                                        .id("pull-review-refresh")
                                        .cursor_pointer()
                                        .size(px(26.0))
                                        .rounded(px(radius::CONTROL))
                                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .tooltip(text_tooltip("Refresh review details", tokens))
                                        .child(lucide_icon(
                                            Icon::RotateCcw,
                                            13.0,
                                            tokens.text_secondary,
                                        ))
                                        .on_click(cx.listener(|app, _ev, _w, cx| {
                                            app.refresh_pull_review(cx);
                                        })),
                                )
                            },
                        )
                        .when_some(fallback_url, |el, url| {
                            el.when_some(
                                open_github_link_button(
                                    "pull-review-open-github",
                                    "GitHub",
                                    url,
                                    tokens,
                                    cx,
                                ),
                                |el, btn| el.child(btn),
                            )
                        }),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(space::SM))
                .text_size(px(font_size::CAPTION))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .when_some(branch_pair, |el, pair| {
                    let full = pair.to_string();
                    el.child(
                        div()
                            .id("pull-review-branch-pair")
                            .min_w_0()
                            .max_w(px(240.0))
                            .truncate()
                            .font_family(mono_family)
                            .tooltip(text_tooltip(full, tokens))
                            .child(pair.to_string()),
                    )
                })
                .when_some(review.resolved_head_sha.as_deref(), |el, sha| {
                    let full = sanitize_single_line(sha);
                    el.child(
                        div()
                            .id("pull-review-head-sha")
                            .font_family(mono_family)
                            .tooltip(text_tooltip(full.clone(), tokens))
                            .child(format!("head {}", short_sha(&full))),
                    )
                })
                .child(account_label)
                .child(if freshness == "Loading…" {
                    super::Loading::inline("Loading…", tokens, reduced)
                        .key(match review.active_section {
                            ReviewSection::Checks => "pull-review-hdr-checks",
                            ReviewSection::Discussion => "pull-review-hdr-discussion",
                        })
                        .immediate_label()
                        .text_size(font_size::CAPTION)
                        .into_any_element()
                } else {
                    freshness.into_any_element()
                }),
        )
}

fn render_section_tabs(
    review: &PullReviewState,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let checks_active = review.active_section == ReviewSection::Checks;
    let discussion_active = review.active_section == ReviewSection::Discussion;

    let tab_btn = |id: &'static str,
                   label: &'static str,
                   active: bool,
                   section: ReviewSection,
                   cx: &mut Context<ZealGuiApp>| {
        div()
            .id(id)
            .cursor_pointer()
            .px(px(space::MD))
            .py(px(space::XS))
            .rounded(px(radius::ROW))
            .when(active, |el| {
                el.bg(ThemeTokens::color(tokens.surface_subtle))
                    .border_b_2()
                    .border_color(ThemeTokens::color(tokens.accent))
            })
            .when(!active, |el| {
                el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
            })
            .text_size(px(font_size::BUTTON))
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(ThemeTokens::color(if active {
                tokens.text_primary
            } else {
                tokens.text_secondary
            }))
            .child(label)
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.set_review_section(section, cx);
            }))
    };

    div()
        .id("pull-review-tabs")
        .flex_shrink_0()
        .px(px(space::MD))
        .py(px(space::XS))
        .border_b_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .flex()
        .items_center()
        .gap(px(space::XS))
        .child(tab_btn(
            "pull-review-tab-checks",
            "Checks",
            checks_active,
            ReviewSection::Checks,
            cx,
        ))
        .child(tab_btn(
            "pull-review-tab-discussion",
            "Discussion",
            discussion_active,
            ReviewSection::Discussion,
            cx,
        ))
}

fn render_recovery_banner(
    title: impl Into<String>,
    detail: Option<&str>,
    url: Option<&str>,
    show_retry: bool,
    settings_label: Option<&'static str>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::AnyElement {
    div()
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .p(px(space::MD))
        .flex()
        .flex_col()
        .gap(px(space::SM))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::SM))
                .child(lucide_icon(
                    Icon::TriangleExclamationPoint,
                    14.0,
                    tokens.warning,
                ))
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(title.into()),
                ),
        )
        .when_some(detail, |el, msg| {
            el.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(sanitize_untrusted_text(msg)),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(space::SM))
                .when(show_retry, |el| {
                    el.child(
                        action_button("pull-review-retry", "Retry", true, tokens).on_click(
                            cx.listener(|app, _ev, _w, cx| {
                                app.review_retry(cx);
                            }),
                        ),
                    )
                })
                .when_some(settings_label, |el, label| {
                    el.child(
                        action_button("pull-review-settings", label, true, tokens).on_click(
                            cx.listener(|app, _ev, _w, cx| {
                                app.open_settings(SettingsSection::Plugins, cx);
                            }),
                        ),
                    )
                })
                .when_some(url, |el, u| {
                    el.when_some(
                        open_github_link_button(
                            "pull-review-recovery-github",
                            "Open on GitHub",
                            u,
                            tokens,
                            cx,
                        ),
                        |el, btn| el.child(btn),
                    )
                }),
        )
        .into_any_element()
}

fn render_disconnected_state(
    review: &PullReviewState,
    fallback_url: Option<&str>,
    private: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let msg = review
        .account_label
        .as_deref()
        .map(|l| {
            format!(
                "Private review details for {} were cleared. Durable PR links remain intact.",
                if private {
                    crate::privacy::HIDDEN.to_string()
                } else {
                    sanitize_single_line(l)
                }
            )
        })
        .unwrap_or_else(|| {
            "Private review details were cleared after disconnect. Durable PR links remain intact."
                .to_string()
        });
    render_recovery_banner(
        "GitHub account disconnected",
        Some(&msg),
        fallback_url,
        false,
        Some("Reconnect"),
        tokens,
        cx,
    )
}

fn render_unlinked_state(
    fallback_url: Option<&str>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    render_recovery_banner(
        "Pull request unlinked",
        Some(
            "This pull request is no longer linked to the current conversation. Private details were cleared.",
        ),
        fallback_url,
        false,
        None,
        tokens,
        cx,
    )
}

fn render_no_account_state(
    fallback_url: Option<&str>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    render_recovery_banner(
        "No GitHub account configured",
        Some(
            "Add a read-only GitHub token in Settings → Plugins & Connections to inspect checks and discussion. PR cards still work without one.",
        ),
        fallback_url,
        false,
        Some("Open Settings"),
        tokens,
        cx,
    )
}

fn render_draft_text_with_caret(
    text: &str,
    focused: bool,
    cursor: crate::text_cursor::TextCursor,
) -> String {
    if !focused {
        return text.to_string();
    }
    let (line_idx, col) = cursor.line_and_offset(text);
    let mut out = String::with_capacity(text.len() + 1);
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if i == line_idx {
            let safe_col = col.min(line.len());
            let mut split = safe_col;
            while split > 0 && !line.is_char_boundary(split) {
                split -= 1;
            }
            out.push_str(&line[..split]);
            out.push('|');
            out.push_str(&line[split..]);
        } else {
            out.push_str(line);
        }
    }
    out
}

fn draft_field_container(
    id: impl Into<gpui::ElementId>,
    focused: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .cursor_text()
        .w_full()
        .px(px(space::SM))
        .py(px(space::XS))
        .rounded(px(radius::CONTROL))
        .border_1()
        .border_color(ThemeTokens::color(if focused {
            tokens.border_focus
        } else {
            tokens.border_subtle
        }))
        .bg(ThemeTokens::color(tokens.surface_input_subtle))
}

fn render_proposed_diff(
    original_title: Option<&str>,
    original_body: Option<&str>,
    current_title: &str,
    current_body: &str,
    mono_family: &'static str,
    tokens: &ThemeTokens,
) -> gpui::AnyElement {
    let title_changed = original_title.is_some_and(|orig| orig != current_title);
    let orig_lines: Vec<&str> = original_body.unwrap_or_default().lines().collect();
    let curr_lines: Vec<&str> = current_body.lines().collect();
    let body_changed = original_body.is_some_and(|orig| orig != current_body);

    if !title_changed && !body_changed {
        return div()
            .text_size(px(font_size::TRIGGER))
            .text_color(ThemeTokens::color(tokens.text_secondary))
            .child("No changes compared to the current remote PR.")
            .into_any_element();
    }

    let mut diff_box = div()
        .rounded(px(radius::CONTROL))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_canvas))
        .p(px(space::SM))
        .flex()
        .flex_col()
        .gap(px(space::XS))
        .font_family(mono_family)
        .text_size(px(font_size::CAPTION));

    if title_changed {
        let orig = original_title.unwrap_or_default();
        diff_box = diff_box
            .child(
                div()
                    .px(px(space::XS))
                    .rounded(px(4.0))
                    .bg(ThemeTokens::color(tokens.status_danger_bg))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(format!("- Title: {}", sanitize_single_line(orig))),
            )
            .child(
                div()
                    .px(px(space::XS))
                    .rounded(px(4.0))
                    .bg(ThemeTokens::color(tokens.status_ready_bg))
                    .text_color(ThemeTokens::color(tokens.status_ready_text))
                    .child(format!("+ Title: {}", sanitize_single_line(current_title))),
            );
    }

    if body_changed {
        let max_len = orig_lines.len().max(curr_lines.len());
        let mut shown = 0usize;
        for i in 0..max_len {
            let a = orig_lines.get(i).copied();
            let b = curr_lines.get(i).copied();
            if a == b {
                continue;
            }
            if shown >= 20 {
                diff_box = diff_box.child(
                    div()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("…more changed lines omitted from preview"),
                );
                break;
            }
            if let Some(old_line) = a {
                diff_box = diff_box.child(
                    div()
                        .px(px(space::XS))
                        .rounded(px(4.0))
                        .bg(ThemeTokens::color(tokens.status_danger_bg))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(format!("- {}", sanitize_untrusted_text(old_line))),
                );
            }
            if let Some(new_line) = b {
                diff_box = diff_box.child(
                    div()
                        .px(px(space::XS))
                        .rounded(px(4.0))
                        .bg(ThemeTokens::color(tokens.status_ready_bg))
                        .text_color(ThemeTokens::color(tokens.status_ready_text))
                        .child(format!("+ {}", sanitize_untrusted_text(new_line))),
                );
            }
            shown += 1;
        }
    }

    diff_box.into_any_element()
}

fn render_draft_view(
    review: &PullReviewState,
    mono_family: &'static str,
    private: bool,
    reduced: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let shown_name = move |name: &str| {
        if private {
            crate::privacy::HIDDEN.to_string()
        } else {
            sanitize_single_line(name)
        }
    };
    let draft = &review.draft;
    let evidence = draft.evidence.as_ref();
    let is_update = draft.existing_pull.is_some();

    let mut scroll_body = div()
        .id("pull-draft-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p(px(space::MD))
        .flex()
        .flex_col()
        .gap(px(space::MD));

    // Inline confirmation before discarding unsaved edits.
    if draft.discard_confirm {
        scroll_body = scroll_body.child(
            div()
                .id("pull-draft-discard-banner")
                .rounded(px(radius::ROW))
                .border_1()
                .border_color(ThemeTokens::color(tokens.warning))
                .bg(ThemeTokens::color(tokens.status_warning_bg))
                .p(px(space::SM))
                .flex()
                .flex_col()
                .gap(px(space::SM))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .child(lucide_icon(
                            Icon::TriangleExclamationPoint,
                            14.0,
                            tokens.warning,
                        ))
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Discard unsaved draft edits?"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .child(
                            action_button("pull-draft-keep", "Keep editing", true, tokens)
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.keep_editing_draft(cx);
                                })),
                        )
                        .child(
                            action_button("pull-draft-discard", "Discard draft", false, tokens)
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.confirm_discard_draft(cx);
                                })),
                        ),
                ),
        );
    }

    if draft.loading {
        scroll_body = scroll_body.child(
            super::Loading::inline(
                "Collecting session file changes and verification evidence…",
                tokens,
                reduced,
            )
            .key("pull-draft-collect"),
        );
    }

    if let Some(err) = draft.error.as_deref() {
        scroll_body = scroll_body.child(
            div()
                .rounded(px(radius::ROW))
                .border_1()
                .border_color(ThemeTokens::color(tokens.danger))
                .bg(ThemeTokens::color(tokens.status_danger_bg))
                .p(px(space::SM))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(sanitize_untrusted_text(err)),
                )
                .child(
                    action_button("pull-draft-retry", "Retry", false, tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            app.rebuild_pull_draft(cx);
                        }),
                    ),
                ),
        );
    }

    // Repository & branches group.
    let mut repo_group = div()
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .p(px(space::SM))
        .flex()
        .flex_col()
        .gap(px(space::SM))
        .child(section_heading("Repository & branches", tokens));

    if let Some(ev) = evidence {
        if ev.available_remotes.len() > 1 {
            let needs_selection = draft.selected_remote.is_none();
            repo_group = repo_group.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::XS))
                    .child(
                        div()
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(if needs_selection {
                                tokens.warning
                            } else {
                                tokens.text_secondary
                            }))
                            .child(if needs_selection {
                                "Multiple GitHub remotes detected — select target repository:"
                            } else {
                                "Target repository remote:"
                            }),
                    )
                    .child(div().flex().flex_wrap().gap(px(space::XS)).children(
                        ev.available_remotes.iter().enumerate().map(|(idx, rem)| {
                            let selected = draft.selected_remote.as_ref().is_some_and(|(o, r)| {
                                o.eq_ignore_ascii_case(&rem.owner)
                                    && r.eq_ignore_ascii_case(&rem.repo)
                            });
                            let owner = rem.owner.clone();
                            let repo = rem.repo.clone();
                            let label = format!(
                                "{}: {}/{}",
                                sanitize_single_line(&rem.remote_name),
                                shown_name(&rem.owner),
                                shown_name(&rem.repo)
                            );
                            action_button(("pull-draft-remote", idx), label, selected, tokens)
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.select_draft_remote(owner.clone(), repo.clone(), cx);
                                }))
                        }),
                    )),
            );
        } else if let Some((o, r)) = draft.selected_remote.as_ref().or(ev.target_repo.as_ref()) {
            repo_group = repo_group.child(
                div()
                    .font_family(mono_family)
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(format!("Target: {}/{}", shown_name(o), shown_name(r))),
            );
        }

        if ev.is_fork {
            let head_label = format!(
                "{}/{}:{}",
                shown_name(ev.head_owner.as_deref().unwrap_or("unknown")),
                shown_name(ev.head_repo.as_deref().unwrap_or("unknown")),
                sanitize_single_line(&draft.head_branch)
            );
            let base_label = match draft.selected_remote.as_ref().or(ev.target_repo.as_ref()) {
                Some((o, r)) => format!(
                    "{}/{}:{}",
                    shown_name(o),
                    shown_name(r),
                    sanitize_single_line(&draft.base_branch)
                ),
                None => sanitize_single_line(&draft.base_branch),
            };
            repo_group = repo_group.child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .font_family(mono_family)
                    .child(format!("Fork: {head_label} → {base_label}")),
            );
        }
    }

    // Base & Head branch inputs.
    let base_focused = draft.focused_field == PullDraftField::BaseBranch;
    let head_focused = draft.focused_field == PullDraftField::HeadBranch;
    let base_display = if draft.base_branch.is_empty() && !base_focused {
        "main".to_string()
    } else {
        render_draft_text_with_caret(&draft.base_branch, base_focused, draft.cursor)
    };
    let head_display = if draft.head_branch.is_empty() && !head_focused {
        "current branch".to_string()
    } else {
        render_draft_text_with_caret(&draft.head_branch, head_focused, draft.cursor)
    };

    repo_group = repo_group.child(
        div()
            .flex()
            .items_start()
            .gap(px(space::SM))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child("Base branch"),
                    )
                    .child(
                        draft_field_container("pull-draft-base-input", base_focused, tokens)
                            .font_family(mono_family)
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(
                                if draft.base_branch.is_empty() && !base_focused {
                                    tokens.text_secondary
                                } else {
                                    tokens.text_primary
                                },
                            ))
                            .child(base_display)
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                app.focus_draft_field(PullDraftField::BaseBranch, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child("Head branch"),
                    )
                    .child(
                        draft_field_container("pull-draft-head-input", head_focused, tokens)
                            .font_family(mono_family)
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(
                                if draft.head_branch.is_empty() && !head_focused {
                                    tokens.text_secondary
                                } else {
                                    tokens.text_primary
                                },
                            ))
                            .child(head_display)
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                app.focus_draft_field(PullDraftField::HeadBranch, cx);
                            })),
                    ),
            ),
    );

    if let Some(ev) = evidence {
        let (pub_icon, pub_color, pub_text) = if ev.head_published {
            let sha = ev.head_sha.as_deref().map(short_sha).unwrap_or_default();
            (
                Icon::Check,
                tokens.status_ready_text,
                format!("Published branch matches local HEAD ({sha})."),
            )
        } else {
            (
                Icon::TriangleExclamationPoint,
                tokens.warning,
                "Local changes or branch are not published yet. Drafting only — Zeal never pushes implicitly.".to_string(),
            )
        };
        repo_group = repo_group.child(
            div()
                .flex()
                .items_center()
                .gap(px(space::XS))
                .child(lucide_icon(pub_icon, 13.0, pub_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(pub_text),
                ),
        );
    }

    scroll_body = scroll_body.child(repo_group);

    // Supporting evidence group (verification + safe changed paths).
    if let Some(ev) = evidence {
        let (v_icon, v_color, v_badge) = if ev.tests_verified {
            (Icon::Check, tokens.status_ready_text, "Verified")
        } else {
            (Icon::TriangleExclamationPoint, tokens.warning, "Unverified")
        };
        let mut ev_group = div()
            .rounded(px(radius::ROW))
            .bg(ThemeTokens::color(tokens.surface_raised))
            .border_1()
            .border_color(ThemeTokens::color(tokens.border_subtle))
            .p(px(space::SM))
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .child(section_heading("Session evidence", tokens))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::XS))
                    .child(lucide_icon(v_icon, 13.0, v_color))
                    .child(
                        div()
                            .text_size(px(font_size::CAPTION))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ThemeTokens::color(v_color))
                            .child(v_badge),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(sanitize_untrusted_text(&ev.verification_summary)),
                    ),
            );

        if ev.changed_paths.is_empty() {
            ev_group = ev_group.child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("No eligible changed files detected in this checkout."),
            );
        } else {
            let mut list = div().flex().flex_col().gap(px(2.0));
            for (idx, path) in ev.changed_paths.iter().take(12).enumerate() {
                let full = sanitize_single_line(path);
                let elided = middle_elide(&full, 44);
                list = list.child(
                    div()
                        .id(("pull-draft-path", idx))
                        .font_family(mono_family)
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .truncate()
                        .tooltip(text_tooltip(full, tokens))
                        .child(elided),
                );
            }
            if ev.changed_paths.len() > 12 {
                list = list.child(
                    div()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(format!("…and {} more file(s)", ev.changed_paths.len() - 12)),
                );
            }
            ev_group = ev_group.child(list);
        }

        if ev.omitted_protected_count > 0 {
            ev_group = ev_group.child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(format!(
                        "{} protected file(s) omitted from draft evidence.",
                        ev.omitted_protected_count
                    )),
            );
        }

        scroll_body = scroll_body.child(ev_group);
    }

    // Editable Title & Body group.
    let title_focused = draft.focused_field == PullDraftField::Title;
    let body_focused = draft.focused_field == PullDraftField::Body;
    let title_display = if draft.title.is_empty() && !title_focused {
        "Pull request title".to_string()
    } else {
        render_draft_text_with_caret(&draft.title, title_focused, draft.cursor)
    };
    let body_display = if draft.body.is_empty() && !body_focused {
        "Describe your changes…".to_string()
    } else {
        render_draft_text_with_caret(&draft.body, body_focused, draft.cursor)
    };

    let edit_group = div()
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .p(px(space::SM))
        .flex()
        .flex_col()
        .gap(px(space::SM))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .child(section_heading(
                    if is_update {
                        "Edit PR title & description"
                    } else {
                        "Draft title & description"
                    },
                    tokens,
                ))
                .when(review.draft_dirty, |el| {
                    el.child(
                        div()
                            .text_size(px(font_size::CAPTION))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child("Unsaved edits"),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Title"),
                )
                .child(
                    draft_field_container("pull-draft-title-input", title_focused, tokens)
                        .text_size(px(font_size::BASE))
                        .text_color(ThemeTokens::color(if draft.title.is_empty() && !title_focused {
                            tokens.text_secondary
                        } else {
                            tokens.text_primary
                        }))
                        .child(title_display)
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.focus_draft_field(PullDraftField::Title, cx);
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Description"),
                )
                .child(
                    draft_field_container("pull-draft-body-input", body_focused, tokens)
                        .min_h(px(120.0))
                        .max_h(px(260.0))
                        .overflow_y_scroll()
                        .font_family(mono_family)
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(if draft.body.is_empty() && !body_focused {
                            tokens.text_secondary
                        } else {
                            tokens.text_primary
                        }))
                        .child(body_display)
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.focus_draft_field(PullDraftField::Body, cx);
                        })),
                ),
        )
        .child(
            div()
                .text_size(px(font_size::CAPTION))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("Editing works without write credentials. Publishing or updating requires explicit confirmation."),
        );

    scroll_body = scroll_body.child(edit_group);

    // Proposed diff preview in Edit/Update PR mode.
    if is_update && (draft.original_title.is_some() || draft.original_body.is_some()) {
        scroll_body = scroll_body.child(
            div()
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(tokens.surface_raised))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .p(px(space::SM))
                .flex()
                .flex_col()
                .gap(px(space::XS))
                .child(section_heading("Proposed changes", tokens))
                .child(render_proposed_diff(
                    draft.original_title.as_deref(),
                    draft.original_body.as_deref(),
                    &draft.title,
                    &draft.body,
                    mono_family,
                    tokens,
                )),
        );
    }

    let prepare_label = if is_update {
        "Preview Update PR"
    } else {
        "Preview Create PR"
    };
    let can_prepare = !review.disconnected
        && !review.mutation.preparing
        && !review.mutation.confirming
        && !review.mutation.unresolved_unknown
        && review.account_id.is_some()
        && if is_update {
            draft.has_remote_diff() && draft.original_title.is_some()
        } else {
            evidence.is_some_and(|e| e.head_published)
                && draft.selected_remote.is_some()
                && !draft.base_branch.trim().is_empty()
                && !draft.head_branch.trim().is_empty()
                && !draft.title.trim().is_empty()
        };

    if let Some(err) = review.mutation.prepare_error.as_deref() {
        scroll_body = scroll_body.child(
            div()
                .id("pull-draft-mutation-error")
                .rounded(px(radius::ROW))
                .border_1()
                .border_color(ThemeTokens::color(tokens.danger))
                .bg(ThemeTokens::color(tokens.status_danger_bg))
                .p(px(space::SM))
                .flex()
                .items_center()
                .gap(px(space::XS))
                .child(lucide_icon(
                    Icon::TriangleExclamationPoint,
                    13.0,
                    tokens.danger,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(sanitize_untrusted_text(err)),
                ),
        );
    }

    let footer = div()
        .id("pull-draft-footer")
        .flex_shrink_0()
        .px(px(space::MD))
        .py(px(space::SM))
        .border_t_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(space::SM))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::XS))
                .child(
                    action_button("pull-draft-back", "Back", false, tokens).on_click(cx.listener(
                        |app, _ev, _w, cx| {
                            app.close_pull_review(cx);
                        },
                    )),
                )
                .child(
                    action_button("pull-draft-refresh", "Refresh evidence", false, tokens)
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.rebuild_pull_draft(cx);
                        })),
                ),
        )
        .child(
            action_button(
                "pull-draft-preview-mutation",
                if review.mutation.preparing {
                    ""
                } else {
                    prepare_label
                },
                can_prepare,
                tokens,
            )
            .when(review.mutation.preparing, |el| {
                el.child(
                    super::Loading::inline("Checking…", tokens, reduced)
                        .key("pull-draft-prepare-btn")
                        .immediate_label(),
                )
            })
            .when(!can_prepare, |el| el.opacity(0.5))
            .when(can_prepare, |el| {
                el.on_click(cx.listener(|app, _ev, _w, cx| {
                    app.prepare_draft_mutation(cx);
                }))
            }),
        );

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(scroll_body)
        .child(footer)
}

fn current_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn merge_method_label(method: PullMergeMethod) -> &'static str {
    match method {
        PullMergeMethod::Merge => "Merge",
        PullMergeMethod::Squash => "Squash",
        PullMergeMethod::Rebase => "Rebase",
    }
}

fn render_merge_bar(
    review: &PullReviewState,
    reduced: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let can_merge = !review.disconnected
        && !review.unlinked
        && review.resolved_head_sha.is_some()
        && !review.mutation.preparing
        && !review.mutation.confirming
        && !review.mutation.unresolved_unknown;
    let active_method = review.mutation.merge_method;

    let bar = div()
        .id("pull-review-merge-bar")
        .flex_shrink_0()
        .px(px(space::MD))
        .py(px(space::XS))
        .border_b_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(space::SM))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::XS))
                .children([
                    PullMergeMethod::Merge,
                    PullMergeMethod::Squash,
                    PullMergeMethod::Rebase,
                ]
                .into_iter()
                .enumerate()
                .map(|(idx, method)| {
                    action_button(
                        ("pull-merge-method", idx),
                        merge_method_label(method),
                        active_method == method,
                        tokens,
                    )
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.set_pull_merge_method(method, cx);
                    }))
                })),
        )
        .child(
            action_button(
                "pull-review-merge-btn",
                if review.mutation.preparing {
                    ""
                } else {
                    "Merge PR"
                },
                false,
                tokens,
            )
            .when(review.mutation.preparing, |el| {
                el.child(
                    super::Loading::inline("Checking…", tokens, reduced)
                        .key("pull-review-merge-btn")
                        .immediate_label(),
                )
            })
            .tooltip(text_tooltip(
                "Prepare a single-use merge confirmation (never deletes branch or bypasses protections)",
                tokens,
            ))
            .when(!can_merge, |el| el.opacity(0.5))
            .when(can_merge, |el| {
                el.on_click(cx.listener(|app, _ev, _w, cx| {
                    app.prepare_merge_mutation(cx);
                }))
            }),
        );

    let mut wrapper = div().flex().flex_col().child(bar);
    if let Some(err) = review.mutation.prepare_error.as_deref() {
        wrapper = wrapper.child(
            div()
                .px(px(space::MD))
                .py(px(space::XS))
                .bg(ThemeTokens::color(tokens.status_danger_bg))
                .border_b_1()
                .border_color(ThemeTokens::color(tokens.danger))
                .text_size(px(font_size::CAPTION))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(sanitize_untrusted_text(err)),
        );
    }
    wrapper
}

fn render_pull_mutation_confirm_panel(
    review: &PullReviewState,
    preview: &PendingPullPreview,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let remaining = preview.expires_at_unix.saturating_sub(current_unix_secs());
    let expired = remaining <= 0;
    let primary_label = match &preview.intent {
        PullIntent::Create { .. } => "Create PR",
        PullIntent::Update { .. } => "Update PR",
        PullIntent::Merge { .. } => "Merge PR",
    };
    let cancel_focused = review.mutation.cancel_focused;
    let confirming = review.mutation.confirming;
    let can_confirm = !expired && !confirming && !review.disconnected;

    let mut panel = div()
        .id("pull-mutation-confirm-panel")
        .flex_shrink_0()
        .p(px(space::MD))
        .border_b_1()
        .border_color(ThemeTokens::color(if expired {
            tokens.danger
        } else {
            tokens.warning
        }))
        .bg(ThemeTokens::color(if expired {
            tokens.status_danger_bg
        } else {
            tokens.status_warning_bg
        }))
        .flex()
        .flex_col()
        .gap(px(space::SM))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .child(lucide_icon(
                            Icon::TriangleExclamationPoint,
                            14.0,
                            if expired {
                                tokens.danger
                            } else {
                                tokens.warning
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(format!("Confirm {primary_label}")),
                        ),
                )
                .child(
                    div()
                        .font_family(mono_family)
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(if expired {
                            tokens.danger
                        } else {
                            tokens.text_secondary
                        }))
                        .child(if expired {
                            "Expired — cancel and prepare again".to_string()
                        } else {
                            format!("Expires in {remaining}s")
                        }),
                ),
        )
        .child(
            div()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(sanitize_untrusted_text(&preview.summary)),
        )
        .child(
            div()
                .text_size(px(font_size::CAPTION))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(format!(
                    "Account: {} · Single-use authorization (never pushes or deletes branches).",
                    sanitize_single_line(&preview.account_login)
                )),
        );

    if let PullIntent::Update {
        original_title,
        original_body,
        new_title,
        new_body,
        ..
    } = &preview.intent
    {
        panel = panel.child(render_proposed_diff(
            Some(original_title.as_str()),
            Some(original_body.as_str()),
            new_title,
            new_body,
            mono_family,
            tokens,
        ));
    }

    panel.child(
        div()
            .flex()
            .items_center()
            .gap(px(space::SM))
            .child(
                action_button("pull-mutation-cancel", "Cancel", cancel_focused, tokens).when(
                    !confirming,
                    |el| {
                        el.on_click(cx.listener(|app, _ev, _w, cx| {
                            app.cancel_pull_mutation(cx);
                        }))
                    },
                ),
            )
            .child(
                action_button(
                    "pull-mutation-confirm",
                    if confirming {
                        "Submitting…"
                    } else {
                        primary_label
                    },
                    !cancel_focused && can_confirm,
                    tokens,
                )
                .when(!can_confirm, |el| el.opacity(0.5))
                .when(can_confirm, |el| {
                    el.on_click(cx.listener(|app, _ev, _w, cx| {
                        app.confirm_pull_mutation(cx);
                    }))
                }),
            ),
    )
}

fn render_pull_mutation_outcome_banner(
    review: &PullReviewState,
    outcome: &PullMutationOutcome,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let (
        icon,
        border_color,
        bg_color,
        title,
        body,
        url_opt,
        link_target,
        show_reconcile,
        show_refresh,
    ) = match outcome {
        PullMutationOutcome::Succeeded {
            pull,
            url,
            link_error,
            message,
            ..
        } => (
            if link_error.is_some() {
                Icon::TriangleExclamationPoint
            } else {
                Icon::Check
            },
            if link_error.is_some() {
                tokens.warning
            } else {
                tokens.status_ready_text
            },
            if link_error.is_some() {
                tokens.status_warning_bg
            } else {
                tokens.surface_raised
            },
            if link_error.is_some() {
                "Created PR (not linked yet)"
            } else {
                "Completed"
            },
            sanitize_untrusted_text(message),
            url.as_deref(),
            link_error
                .as_ref()
                .and(pull.clone())
                .map(|p| (p, PullSource::Created)),
            false,
            false,
        ),
        PullMutationOutcome::AlreadyExists {
            existing_pull,
            url,
            message,
        } => (
            Icon::TriangleExclamationPoint,
            tokens.warning,
            tokens.status_warning_bg,
            "PR already exists",
            sanitize_untrusted_text(message),
            Some(url.as_str()),
            Some((existing_pull.clone(), PullSource::Manual)),
            false,
            false,
        ),
        PullMutationOutcome::PreconditionFailed { reason } => (
            Icon::TriangleExclamationPoint,
            tokens.warning,
            tokens.status_warning_bg,
            "Comparison out of date",
            sanitize_untrusted_text(reason),
            None,
            None,
            false,
            true,
        ),
        PullMutationOutcome::Rejected { reason } => (
            Icon::X,
            tokens.danger,
            tokens.status_danger_bg,
            "GitHub rejected request",
            sanitize_untrusted_text(reason),
            None,
            None,
            false,
            false,
        ),
        PullMutationOutcome::OutcomeUnknown { reason, .. } => (
            Icon::TriangleExclamationPoint,
            tokens.warning,
            tokens.status_warning_bg,
            "Outcome unknown",
            sanitize_untrusted_text(reason),
            None,
            None,
            true,
            false,
        ),
    };

    div()
        .id("pull-mutation-outcome-banner")
        .flex_shrink_0()
        .px(px(space::MD))
        .py(px(space::SM))
        .border_b_1()
        .border_color(ThemeTokens::color(border_color))
        .bg(ThemeTokens::color(bg_color))
        .flex()
        .flex_col()
        .gap(px(space::XS))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::XS))
                .child(lucide_icon(icon, 13.0, border_color))
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(title),
                ),
        )
        .child(
            div()
                .text_size(px(font_size::CAPTION))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(body),
        )
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(space::XS))
                .when(show_reconcile, |el| {
                    el.child(
                        action_button(
                            "pull-mutation-reconcile",
                            if review.mutation.reconciling {
                                "Reconciling…"
                            } else {
                                "Reconcile with GitHub"
                            },
                            true,
                            tokens,
                        )
                        .when(!review.mutation.reconciling, |el| {
                            el.on_click(cx.listener(|app, _ev, _w, cx| {
                                app.reconcile_pull_mutation(cx);
                            }))
                        }),
                    )
                })
                .when_some(link_target, |el, (key, source)| {
                    el.child(
                        action_button("pull-mutation-link", "Link PR", true, tokens).on_click(
                            cx.listener(move |app, _ev, _w, cx| {
                                app.link_mutation_pull(key.clone(), source, cx);
                            }),
                        ),
                    )
                })
                .when(show_refresh, |el| {
                    el.child(
                        action_button("pull-mutation-refresh", "Refresh", false, tokens).on_click(
                            cx.listener(|app, _ev, _w, cx| {
                                if app.state.active_review().is_some_and(|r| r.draft_mode) {
                                    app.rebuild_pull_draft(cx);
                                } else {
                                    app.refresh_pull_review(cx);
                                }
                            }),
                        ),
                    )
                })
                .when_some(url_opt, |el, url| {
                    el.when_some(
                        open_github_link_button(
                            "pull-mutation-open",
                            "Open on GitHub",
                            url,
                            tokens,
                            cx,
                        ),
                        |el, btn| el.child(btn),
                    )
                }),
        )
}

fn render_checks_section(
    review: &PullReviewState,
    state: &ReviewChecksPageState,
    mono_family: &'static str,
    reduced: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let mut col = div().flex().flex_col().gap(px(space::MD));

    if let Some(failure) = &state.failure {
        col = col.child(render_recovery_banner(
            failure_label(failure),
            state.message.as_deref(),
            state.safe_url.as_deref(),
            true,
            matches!(
                failure,
                ReviewFailureKind::SignedOut | ReviewFailureKind::PermissionDenied
            )
            .then_some("Open Settings"),
            tokens,
            cx,
        ));
    }

    if state.loading && state.page.is_none() {
        return col.child(
            super::Loading::inline("Loading checks…", tokens, reduced)
                .key("pull-review-checks")
                .text_size(font_size::BASE),
        );
    }

    let Some(page) = &state.page else {
        if state.failure.is_none() {
            return col.child(
                div()
                    .text_size(px(font_size::BASE))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("No checks reported yet."),
            );
        }
        return col;
    };

    if page.truncated {
        col = col.child(
            div()
                .text_size(px(font_size::CAPTION))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child("Results truncated by size limit. Open on GitHub for the full list."),
        );
    }

    if page.check_runs.is_empty()
        && page.legacy_statuses.is_empty()
        && page.unmatched_jobs.is_empty()
    {
        return col.child(
            div()
                .text_size(px(font_size::BASE))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("No checks reported for this revision."),
        );
    }

    if !page.check_runs.is_empty() {
        let mut runs_col = div().flex().flex_col().gap(px(space::XS));
        runs_col = runs_col.child(section_heading("Check runs", tokens));
        for check in &page.check_runs {
            let expanded = review.expanded_check_ids.contains(&check.id);
            let log_state = review.resolved_head_sha.as_ref().and_then(|sha| {
                check
                    .job_id
                    .and_then(|job_id| review.job_logs.get(&(sha.clone(), job_id)))
            });
            runs_col = runs_col.child(render_check_run_row(
                check,
                expanded,
                review.resolved_head_sha.is_some(),
                log_state,
                &review.selected_feedback,
                mono_family,
                reduced,
                tokens,
                cx,
            ));
        }
        col = col.child(runs_col);
    }

    if !page.legacy_statuses.is_empty() {
        let mut legacy_col = div().flex().flex_col().gap(px(space::XS));
        legacy_col = legacy_col.child(section_heading("Legacy commit statuses", tokens));
        for status in &page.legacy_statuses {
            legacy_col =
                legacy_col.child(render_legacy_status_row(status, mono_family, tokens, cx));
        }
        col = col.child(legacy_col);
    }

    if !page.unmatched_jobs.is_empty() {
        let mut jobs_col = div().flex().flex_col().gap(px(space::XS));
        jobs_col = jobs_col.child(section_heading("Unmatched Actions jobs", tokens));
        for job in &page.unmatched_jobs {
            let log_state = review
                .resolved_head_sha
                .as_ref()
                .and_then(|sha| review.job_logs.get(&(sha.clone(), job.job_id)));
            jobs_col = jobs_col.child(render_unmatched_job_row(
                job,
                review.resolved_head_sha.is_some(),
                log_state,
                &review.selected_feedback,
                mono_family,
                reduced,
                tokens,
                cx,
            ));
        }
        col = col.child(jobs_col);
    }

    if page.has_more {
        col = col.child(
            div().pt(px(space::XS)).child(
                action_button(
                    "pull-review-checks-load-more",
                    if state.loading_more { "" } else { "Load more" },
                    false,
                    tokens,
                )
                .when(state.loading_more, |el| {
                    el.child(
                        super::Loading::inline("Loading…", tokens, reduced)
                            .key("pull-review-checks-more")
                            .immediate_label(),
                    )
                })
                .when(!state.loading_more, |el| {
                    el.on_click(cx.listener(|app, _ev, _w, cx| {
                        app.load_more_review_page(cx);
                    }))
                }),
            ),
        );
    }

    col
}

#[allow(clippy::too_many_arguments)]
fn render_check_run_row(
    check: &CheckRunDetail,
    expanded: bool,
    has_head_sha: bool,
    log_state: Option<&crate::state::ReviewJobLogState>,
    selected_feedback: &[FeedbackSourceId],
    mono_family: &'static str,
    reduced: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let check_id = check.id;
    let (icon, label, color) =
        check_status_presentation(&check.status, check.conclusion.as_deref(), tokens);
    let full_name = sanitize_single_line(&check.name);
    let mut meta_parts = Vec::new();
    if let Some(p) = check.provider.as_deref().filter(|s| !s.is_empty()) {
        meta_parts.push(sanitize_single_line(p));
    }
    if let Some(wf) = check.workflow_name.as_deref().filter(|s| !s.is_empty()) {
        meta_parts.push(sanitize_single_line(wf));
    }
    if let Some(attempt) = check.run_attempt {
        meta_parts.push(format!("attempt {attempt}"));
    }
    if let Some(job_id) = check.job_id {
        meta_parts.push(format!("job {job_id}"));
    }
    let meta = meta_parts.join(" · ");

    let mut card = div()
        .id(("pull-check-row", check_id))
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(if expanded {
            tokens.border_focus
        } else {
            tokens.border_subtle
        }))
        .flex()
        .flex_col()
        .child(
            div()
                .id(("pull-check-toggle", check_id))
                .cursor_pointer()
                .p(px(space::SM))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.toggle_check_expanded(check_id);
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .min_w_0()
                        .flex_1()
                        .child(lucide_icon(icon, 13.5, color))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .id(("pull-check-name", check_id))
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(font_size::BASE))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .tooltip(text_tooltip(full_name.clone(), tokens))
                                        .child(full_name),
                                )
                                .when(!meta.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(font_size::CAPTION))
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(meta),
                                    )
                                }),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .child(
                            div()
                                .text_size(px(font_size::CAPTION))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(label),
                        )
                        .child(lucide_icon(
                            if expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            12.0,
                            tokens.text_secondary,
                        )),
                ),
        );

    if expanded {
        let mut details = div()
            .px(px(space::SM))
            .pb(px(space::SM))
            .pt(px(space::XS))
            .border_t_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .flex()
            .flex_col()
            .gap(px(space::SM));

        if let Some(step) = check.failed_step.as_deref().filter(|s| !s.is_empty()) {
            details = details.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.danger))
                    .child(format!("Failed step: {}", sanitize_single_line(step))),
            );
        }

        if let Some(summary) = check.summary.as_deref().filter(|s| !s.is_empty()) {
            details = details.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(sanitize_untrusted_text(summary)),
            );
        }

        if !check.annotations.is_empty() {
            let mut ann_col = div().flex().flex_col().gap(px(space::XS));
            for (i, ann) in check.annotations.iter().enumerate() {
                let loc = ann.path.as_deref().map(|p| {
                    let clean = sanitize_single_line(p);
                    match ann.start_line {
                        Some(line) => format!("{clean}:{line}"),
                        None => clean,
                    }
                });
                let full_loc = loc.clone();
                let source = FeedbackSourceId::CheckAnnotation {
                    check_run_id: check_id,
                    annotation_index: i,
                };
                let selected = selected_feedback.contains(&source);
                ann_col = ann_col.child(
                    div()
                        .id(("pull-check-ann", check_id.wrapping_mul(1000) + i as u64))
                        .p(px(space::XS))
                        .rounded(px(radius::CONTROL))
                        .bg(ThemeTokens::color(tokens.surface_canvas))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(space::XS))
                                .child(
                                    loc.map(|l| {
                                        div()
                                            .id((
                                                "pull-check-ann-loc",
                                                check_id.wrapping_mul(1000) + i as u64,
                                            ))
                                            .min_w_0()
                                            .flex_1()
                                            .font_family(mono_family)
                                            .text_size(px(font_size::CAPTION))
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .truncate()
                                            .tooltip(text_tooltip(
                                                full_loc.unwrap_or_default(),
                                                tokens,
                                            ))
                                            .child(middle_elide(&l, 48))
                                            .into_any_element()
                                    })
                                    .unwrap_or_else(|| div().flex_1().into_any_element()),
                                )
                                .when(has_head_sha, |el| {
                                    el.child(feedback_toggle_button(
                                        (
                                            "pull-check-ann-select",
                                            check_id.wrapping_mul(1000) + i as u64,
                                        ),
                                        selected,
                                        source,
                                        tokens,
                                        cx,
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(font_size::TRIGGER))
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(sanitize_untrusted_text(&ann.message)),
                        ),
                );
            }
            details = details.child(ann_col);
        }

        let mut actions = div().flex().items_center().flex_wrap().gap(px(space::SM));

        if check.log_available
            && has_head_sha
            && let (Some(run_id), Some(run_attempt), Some(job_id)) =
                (check.run_id, check.run_attempt, check.job_id)
        {
            actions = actions.child(
                action_button(
                    ("pull-check-load-log", check_id),
                    if log_state.is_some_and(|l| l.loading) {
                        ""
                    } else {
                        "Load log excerpt"
                    },
                    true,
                    tokens,
                )
                .when(log_state.is_some_and(|l| l.loading), |el| {
                    el.child(
                        super::Loading::inline("Loading log…", tokens, reduced)
                            .key(format!("pull-check-log-{check_id}"))
                            .immediate_label(),
                    )
                })
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.request_job_log_excerpt(run_id, run_attempt, job_id, cx);
                })),
            );
        }

        if let Some(url) = check.safe_url.as_deref()
            && let Some(btn) = open_github_link_button(
                ("pull-check-open-url", check_id),
                "Open on GitHub",
                url,
                tokens,
                cx,
            )
        {
            actions = actions.child(btn);
        }

        details = details.child(actions);

        if let Some(ls) = log_state {
            details = details.child(render_job_log_state(
                ls,
                selected_feedback,
                mono_family,
                reduced,
                tokens,
                cx,
            ));
        }

        card = card.child(details);
    }

    card
}

fn render_legacy_status_row(
    status: &LegacyStatusDetail,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let (icon, label, color) = legacy_status_presentation(&status.state, tokens);
    let context = sanitize_single_line(&status.context);
    div()
        .id(("pull-legacy-status", status.id))
        .p(px(space::SM))
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(space::SM))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::SM))
                .min_w_0()
                .flex_1()
                .child(lucide_icon(icon, 13.0, color))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .id(("pull-legacy-ctx", status.id))
                                .font_family(mono_family)
                                .text_size(px(font_size::TRIGGER))
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .truncate()
                                .tooltip(text_tooltip(context.clone(), tokens))
                                .child(context),
                        )
                        .when_some(
                            status.description.as_deref().filter(|s| !s.is_empty()),
                            |el, desc| {
                                el.child(
                                    div()
                                        .text_size(px(font_size::CAPTION))
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .truncate()
                                        .child(sanitize_single_line(desc)),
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
                .gap(px(space::XS))
                .child(
                    div()
                        .text_size(px(font_size::CAPTION))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(label),
                )
                .when_some(status.safe_url.as_deref(), |el, url| {
                    el.when_some(
                        open_github_link_button(
                            ("pull-legacy-open", status.id),
                            "Link",
                            url,
                            tokens,
                            cx,
                        ),
                        |el, btn| el.child(btn),
                    )
                }),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_unmatched_job_row(
    job: &WorkflowJobDetail,
    has_head_sha: bool,
    log_state: Option<&crate::state::ReviewJobLogState>,
    selected_feedback: &[FeedbackSourceId],
    mono_family: &'static str,
    reduced: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let (icon, label, color) =
        check_status_presentation(&job.status, job.conclusion.as_deref(), tokens);
    let run_id = job.run_id;
    let run_attempt = job.run_attempt;
    let job_id = job.job_id;
    let name = sanitize_single_line(&job.name);
    let mut card = div()
        .id(("pull-unmatched-job", job_id))
        .p(px(space::SM))
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .flex()
        .flex_col()
        .gap(px(space::XS))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .min_w_0()
                        .flex_1()
                        .child(lucide_icon(icon, 13.0, color))
                        .child(
                            div()
                                .id(("pull-unmatched-name", job_id))
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .truncate()
                                .tooltip(text_tooltip(name.clone(), tokens))
                                .child(name),
                        ),
                )
                .child(
                    div()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(label),
                ),
        )
        .child(
            div()
                .text_size(px(font_size::CAPTION))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(format!(
                    "run {run_id} · attempt {run_attempt} · job {job_id}"
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(space::SM))
                .when(job.log_available && has_head_sha, |el| {
                    el.child(
                        action_button(
                            ("pull-unmatched-load-log", job_id),
                            if log_state.is_some_and(|l| l.loading) {
                                ""
                            } else {
                                "Load log excerpt"
                            },
                            true,
                            tokens,
                        )
                        .when(log_state.is_some_and(|l| l.loading), |el| {
                            el.child(
                                super::Loading::inline("Loading log…", tokens, reduced)
                                    .key(format!("pull-unmatched-log-{job_id}"))
                                    .immediate_label(),
                            )
                        })
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.request_job_log_excerpt(run_id, run_attempt, job_id, cx);
                        })),
                    )
                })
                .when_some(job.safe_url.as_deref(), |el, url| {
                    el.when_some(
                        open_github_link_button(
                            ("pull-unmatched-open", job_id),
                            "Open on GitHub",
                            url,
                            tokens,
                            cx,
                        ),
                        |el, btn| el.child(btn),
                    )
                }),
        );

    if let Some(ls) = log_state {
        card = card.child(render_job_log_state(
            ls,
            selected_feedback,
            mono_family,
            reduced,
            tokens,
            cx,
        ));
    }
    card
}

fn render_job_log_state(
    ls: &crate::state::ReviewJobLogState,
    selected_feedback: &[FeedbackSourceId],
    mono_family: &'static str,
    reduced: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    if ls.loading {
        return super::Loading::inline("Loading bounded log excerpt…", tokens, reduced)
            .key(format!("pull-job-excerpt-{}-{}", ls.run_id, ls.job_id))
            .text_size(font_size::CAPTION)
            .into_any_element();
    }
    if let Some(excerpt) = &ls.excerpt {
        let mut notes = vec![format!("{} line(s)", excerpt.line_count)];
        if excerpt.truncated {
            notes.push("Truncated".to_string());
        }
        if excerpt.redacted {
            notes.push("Secrets redacted".to_string());
        }
        let source = FeedbackSourceId::JobLogSlice {
            run_id: ls.run_id,
            run_attempt: ls.run_attempt,
            job_id: ls.job_id,
            start_line: 1,
            end_line: excerpt.line_count.max(1),
        };
        let selected = selected_feedback.contains(&source);
        return div()
            .rounded(px(radius::CONTROL))
            .bg(ThemeTokens::color(tokens.surface_canvas))
            .border_1()
            .border_color(ThemeTokens::color(tokens.border_subtle))
            .p(px(space::SM))
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(space::SM))
                    .child(
                        div()
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(notes.join(" · ")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
                            .child(feedback_toggle_button(
                                ("pull-log-select", ls.job_id),
                                selected,
                                source,
                                tokens,
                                cx,
                            ))
                            .when_some(ls.safe_url.as_deref(), |el, url| {
                                el.when_some(
                                    open_github_link_button(
                                        ("pull-log-open", ls.job_id),
                                        "Full log",
                                        url,
                                        tokens,
                                        cx,
                                    ),
                                    |el, btn| el.child(btn),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .font_family(mono_family)
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.terminal_fg))
                    .child(sanitize_untrusted_text(&excerpt.text)),
            )
            .into_any_element();
    }
    if let Some(failure) = &ls.failure {
        return div()
            .rounded(px(radius::CONTROL))
            .bg(ThemeTokens::color(tokens.surface_canvas))
            .p(px(space::SM))
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(failure_label(failure)),
            )
            .when_some(ls.message.as_deref(), |el, m| {
                el.child(
                    div()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(sanitize_untrusted_text(m)),
                )
            })
            .when_some(ls.safe_url.as_deref(), |el, url| {
                el.when_some(
                    open_github_link_button(
                        ("pull-log-fallback", ls.job_id),
                        "Open job on GitHub",
                        url,
                        tokens,
                        cx,
                    ),
                    |el, btn| el.child(btn),
                )
            })
            .into_any_element();
    }
    div().into_any_element()
}

fn render_discussion_section(
    review: &PullReviewState,
    state: &ReviewDiscussionPageState,
    mono_family: &'static str,
    reduced: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let mut col = div().flex().flex_col().gap(px(space::MD));

    if let Some(failure) = &state.failure {
        col = col.child(render_recovery_banner(
            failure_label(failure),
            state.message.as_deref(),
            state.safe_url.as_deref(),
            true,
            matches!(
                failure,
                ReviewFailureKind::SignedOut | ReviewFailureKind::PermissionDenied
            )
            .then_some("Open Settings"),
            tokens,
            cx,
        ));
    }

    if state.loading && state.page.is_none() {
        return col.child(
            super::Loading::inline("Loading discussion…", tokens, reduced)
                .key("pull-review-discussion")
                .text_size(font_size::BASE),
        );
    }

    let Some(page) = &state.page else {
        if state.failure.is_none() {
            return col.child(
                div()
                    .text_size(px(font_size::BASE))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("No discussion loaded yet."),
            );
        }
        return col;
    };

    if page.truncated {
        col = col.child(
            div()
                .text_size(px(font_size::CAPTION))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child("Results truncated by size limit. Open on GitHub for the full discussion."),
        );
    }

    if page.requested_reviewers.is_empty()
        && page.reviews.is_empty()
        && page.issue_comments.is_empty()
        && page.threads.is_empty()
    {
        return col.child(
            div()
                .text_size(px(font_size::BASE))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("No reviewers or comments yet."),
        );
    }

    if !page.requested_reviewers.is_empty() {
        let mut req_col = div().flex().flex_col().gap(px(space::XS));
        req_col = req_col.child(section_heading("Requested reviewers", tokens));
        for (idx, req) in page.requested_reviewers.iter().enumerate() {
            req_col = req_col.child(render_requested_reviewer(idx, req, tokens, cx));
        }
        col = col.child(req_col);
    }

    if !page.reviews.is_empty() {
        let mut rev_col = div().flex().flex_col().gap(px(space::XS));
        rev_col = rev_col.child(section_heading("Submitted reviews", tokens));
        for rev in &page.reviews {
            rev_col = rev_col.child(render_submitted_review(
                rev,
                &review.selected_feedback,
                tokens,
                cx,
            ));
        }
        col = col.child(rev_col);
    }

    if !page.issue_comments.is_empty() {
        let mut msg_col = div().flex().flex_col().gap(px(space::XS));
        msg_col = msg_col.child(section_heading("Conversation", tokens));
        for comment in &page.issue_comments {
            msg_col = msg_col.child(render_issue_comment(
                comment,
                &review.selected_feedback,
                tokens,
                cx,
            ));
        }
        col = col.child(msg_col);
    }

    if !page.threads.is_empty() {
        let mut thread_col = div().flex().flex_col().gap(px(space::SM));
        thread_col = thread_col.child(section_heading("Inline file threads", tokens));
        for thread in &page.threads {
            thread_col = thread_col.child(render_review_thread(
                thread,
                &review.selected_feedback,
                mono_family,
                tokens,
                cx,
            ));
        }
        col = col.child(thread_col);
    }

    if page.has_more {
        col = col.child(
            div().pt(px(space::XS)).child(
                action_button(
                    "pull-review-discussion-load-more",
                    if state.loading_more { "" } else { "Load more" },
                    false,
                    tokens,
                )
                .when(state.loading_more, |el| {
                    el.child(
                        super::Loading::inline("Loading…", tokens, reduced)
                            .key("pull-review-discussion-more")
                            .immediate_label(),
                    )
                })
                .when(!state.loading_more, |el| {
                    el.on_click(cx.listener(|app, _ev, _w, cx| {
                        app.load_more_review_page(cx);
                    }))
                }),
            ),
        );
    }

    col
}

fn render_requested_reviewer(
    idx: usize,
    req: &RequestedReviewer,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let (label, kind, url) = match req {
        RequestedReviewer::User { login, safe_url } => (
            sanitize_single_line(login),
            "User · Awaiting review",
            safe_url.as_deref(),
        ),
        RequestedReviewer::Team {
            name,
            slug,
            safe_url,
        } => {
            let display = if name.is_empty() { slug } else { name };
            (
                sanitize_single_line(display),
                "Team · Awaiting review",
                safe_url.as_deref(),
            )
        }
    };
    div()
        .id(("pull-requested-reviewer", idx))
        .p(px(space::SM))
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(space::SM))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::SM))
                .min_w_0()
                .child(lucide_icon(Icon::Clock, 13.0, tokens.warning))
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .truncate()
                        .child(label),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(space::XS))
                .child(
                    div()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(kind),
                )
                .when_some(url, |el, u| {
                    el.when_some(
                        open_github_link_button(("pull-req-open", idx), "Link", u, tokens, cx),
                        |el, btn| el.child(btn),
                    )
                }),
        )
}

fn render_submitted_review(
    review: &SubmittedReview,
    selected_feedback: &[FeedbackSourceId],
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let (icon, decision, color) =
        review_decision_presentation(&review.state, review.dismissed, tokens);
    let has_body = !review.body.trim().is_empty();
    let source = FeedbackSourceId::ReviewSummary {
        review_id: review.id,
    };
    let selected = selected_feedback.contains(&source);
    div()
        .id(("pull-submitted-review", review.id))
        .p(px(space::SM))
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .flex()
        .flex_col()
        .gap(px(space::XS))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .min_w_0()
                        .child(lucide_icon(icon, 13.0, color))
                        .child(
                            div()
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .truncate()
                                .child(sanitize_single_line(&review.author)),
                        )
                        .child(
                            div()
                                .text_size(px(font_size::CAPTION))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(decision),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .when_some(review.submitted_at.as_deref(), |el, ts| {
                            el.child(
                                div()
                                    .text_size(px(font_size::CAPTION))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(sanitize_single_line(ts)),
                            )
                        })
                        .when(has_body, |el| {
                            el.child(feedback_toggle_button(
                                ("pull-review-item-select", review.id),
                                selected,
                                source,
                                tokens,
                                cx,
                            ))
                        })
                        .when_some(review.safe_url.as_deref(), |el, url| {
                            el.when_some(
                                open_github_link_button(
                                    ("pull-review-item-open", review.id),
                                    "Link",
                                    url,
                                    tokens,
                                    cx,
                                ),
                                |el, btn| el.child(btn),
                            )
                        }),
                ),
        )
        .when(!review.body.trim().is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(font_size::BASE))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(sanitize_untrusted_text(&review.body)),
            )
        })
}

fn render_issue_comment(
    comment: &IssueComment,
    selected_feedback: &[FeedbackSourceId],
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let source = FeedbackSourceId::IssueComment {
        comment_id: comment.id,
    };
    let selected = selected_feedback.contains(&source);
    div()
        .id(("pull-issue-comment", comment.id))
        .p(px(space::SM))
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .flex()
        .flex_col()
        .gap(px(space::XS))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .truncate()
                        .child(sanitize_single_line(&comment.author)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .when_some(
                            comment
                                .updated_at
                                .as_deref()
                                .or(comment.created_at.as_deref()),
                            |el, ts| {
                                el.child(
                                    div()
                                        .text_size(px(font_size::CAPTION))
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child(sanitize_single_line(ts)),
                                )
                            },
                        )
                        .child(feedback_toggle_button(
                            ("pull-issue-select", comment.id),
                            selected,
                            source,
                            tokens,
                            cx,
                        ))
                        .when_some(comment.safe_url.as_deref(), |el, url| {
                            el.when_some(
                                open_github_link_button(
                                    ("pull-issue-open", comment.id),
                                    "Link",
                                    url,
                                    tokens,
                                    cx,
                                ),
                                |el, btn| el.child(btn),
                            )
                        }),
                ),
        )
        .child(
            div()
                .text_size(px(font_size::BASE))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(sanitize_untrusted_text(&comment.body)),
        )
}

fn render_inline_comment(
    comment: &ReviewComment,
    is_reply: bool,
    selected_feedback: &[FeedbackSourceId],
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let source = FeedbackSourceId::InlineComment {
        comment_id: comment.id,
    };
    let selected = selected_feedback.contains(&source);
    div()
        .id(("pull-inline-comment", comment.id))
        .when(is_reply, |el| {
            el.pl(px(space::MD))
                .border_l_2()
                .border_color(ThemeTokens::color(tokens.border_subtle))
        })
        .flex()
        .flex_col()
        .gap(px(space::XS))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .truncate()
                        .child(sanitize_single_line(&comment.author)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .when_some(comment.created_at.as_deref(), |el, ts| {
                            el.child(
                                div()
                                    .text_size(px(font_size::CAPTION))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(sanitize_single_line(ts)),
                            )
                        })
                        .child(feedback_toggle_button(
                            ("pull-inline-select", comment.id),
                            selected,
                            source,
                            tokens,
                            cx,
                        ))
                        .when_some(comment.safe_url.as_deref(), |el, url| {
                            el.when_some(
                                open_github_link_button(
                                    ("pull-inline-open", comment.id),
                                    "Link",
                                    url,
                                    tokens,
                                    cx,
                                ),
                                |el, btn| el.child(btn),
                            )
                        }),
                ),
        )
        .child(
            div()
                .text_size(px(font_size::BASE))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(sanitize_untrusted_text(&comment.body)),
        )
}

fn render_review_thread(
    thread: &ReviewThread,
    selected_feedback: &[FeedbackSourceId],
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let root = &thread.root;
    let path = sanitize_single_line(&root.path);
    let line_label = match (root.line, root.original_line) {
        (Some(line), _) => format!("L{line}"),
        (None, Some(orig)) => format!("was L{orig}"),
        (None, None) => "file".to_string(),
    };
    let full_loc = format!("{path} · {line_label}");
    let elided_path = middle_elide(&path, 40);

    let mut card = div()
        .id(("pull-thread", root.id))
        .p(px(space::SM))
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .flex()
        .flex_col()
        .gap(px(space::SM))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .child(
                    div()
                        .id(("pull-thread-loc", root.id))
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .font_family(mono_family)
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .tooltip(text_tooltip(full_loc, tokens))
                        .child(format!("{elided_path} · {line_label}")),
                )
                .when(root.outdated, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .px(px(space::XS))
                            .py(px(1.0))
                            .rounded(px(radius::KEYCAP))
                            .bg(ThemeTokens::color(tokens.status_warning_bg))
                            .text_size(px(font_size::CAPTION))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child("Outdated"),
                    )
                }),
        )
        .child(render_inline_comment(
            root,
            false,
            selected_feedback,
            tokens,
            cx,
        ));

    for reply in &thread.replies {
        card = card.child(render_inline_comment(
            reply,
            true,
            selected_feedback,
            tokens,
            cx,
        ));
    }
    card
}
