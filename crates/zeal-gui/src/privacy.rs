//! Privacy mode: what the desktop app hides while the screen is shared.
//!
//! Only drawn text changes. Commands, stored data and identities keep the real values.

use crate::state::PullReviewState;
use zeal_protocol::{PullIntent, PullMutationOutcome, RequestedReviewer};

/// Stands in for a hidden value.
pub const HIDDEN: &str = "••••";

/// Hides emails, absolute folder paths, and GitHub repository names in `text`.
///
/// Path ends are not knowable in prose (folders may contain spaces), so a path
/// hides everything up to the next quote, comma, bracket, or dash separator.
#[must_use]
pub fn mask_text(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if starts(&chars[i..], "github.com/") || starts(&chars[i..], "github.com:") {
            out.extend(&chars[i..i + 11]);
            out.extend(HIDDEN.chars());
            i += 11;
            while i < chars.len() && !chars[i].is_whitespace() && !"\"'<>)],;".contains(chars[i]) {
                i += 1;
            }
        } else if path_starts(&chars, i) {
            out.extend(HIDDEN.chars());
            i = path_end(&chars, i);
        } else if chars[i] == '@'
            && let Some(end) = domain_end(&chars, i + 1)
            && out.last().is_some_and(|&c| is_local(c))
        {
            while out.last().is_some_and(|&c| is_local(c)) {
                out.pop();
            }
            out.extend(HIDDEN.chars());
            i = end;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out.into_iter().collect()
}

/// Hides account and repository names, reviewer and commenter logins, and the feedback
/// preview's attributions in a copy of `review` made for drawing. The fields its
/// buttons send keep the real values.
pub(crate) fn mask_review_messages(review: &mut PullReviewState) {
    let mut repos: Vec<(String, String)> = review
        .target
        .iter()
        .map(|target| &target.pull)
        .chain(&review.draft.existing_pull)
        .map(|pull| (pull.owner.clone(), pull.repo.clone()))
        .chain(review.draft.selected_remote.clone())
        .chain(review.mutation.unresolved_repo.clone())
        .chain([(
            review.draft.head_owner.clone(),
            review.draft.head_repo.clone(),
        )])
        .collect();
    if let Some(evidence) = &review.draft.evidence {
        repos.extend(evidence.target_repo.clone());
        repos.extend(evidence.head_owner.clone().zip(evidence.head_repo.clone()));
    }
    match review.mutation.preview.as_ref().map(|p| &p.intent) {
        Some(PullIntent::Create {
            repo_owner,
            repo_name,
            head_owner,
            head_repo,
            ..
        }) => repos.extend([
            (repo_owner.clone(), repo_name.clone()),
            (head_owner.clone(), head_repo.clone()),
        ]),
        Some(PullIntent::Update { pull, .. } | PullIntent::Merge { pull, .. }) => {
            repos.push((pull.owner.clone(), pull.repo.clone()));
        }
        None => {}
    }
    repos.retain(|(owner, _)| !owner.is_empty());
    let hide = |text: &mut String| {
        for (owner, repo) in &repos {
            *text = text
                .replace(&format!("{owner}/{repo}"), HIDDEN)
                .replace(&format!("{owner}:"), &format!("{HIDDEN}:"));
        }
        *text = mask_text(text);
    };
    let mutation = &mut review.mutation;
    for error in [
        &mut review.draft.error,
        &mut review.feedback.error,
        &mut review.checks.message,
        &mut review.discussion.message,
        &mut mutation.prepare_error,
    ] {
        error.iter_mut().for_each(hide);
    }
    if let Some(preview) = &mut mutation.preview {
        hide(&mut preview.summary);
        preview.account_login = HIDDEN.to_string();
    }
    match &mut mutation.last_outcome {
        Some(
            PullMutationOutcome::Succeeded { message, .. }
            | PullMutationOutcome::AlreadyExists { message, .. },
        ) => hide(message),
        Some(
            PullMutationOutcome::PreconditionFailed { reason }
            | PullMutationOutcome::Rejected { reason }
            | PullMutationOutcome::OutcomeUnknown { reason, .. },
        ) => hide(reason),
        None => {}
    }
    for log in review.job_logs.values_mut() {
        log.message.iter_mut().for_each(hide);
    }
    if let Some(page) = &mut review.discussion.page {
        for reviewer in &mut page.requested_reviewers {
            match reviewer {
                RequestedReviewer::User { login, .. } => *login = HIDDEN.to_string(),
                RequestedReviewer::Team { name, slug, .. } => {
                    *name = HIDDEN.to_string();
                    *slug = HIDDEN.to_string();
                }
            }
        }
        let authors = page
            .reviews
            .iter_mut()
            .map(|review| &mut review.author)
            .chain(page.issue_comments.iter_mut().map(|c| &mut c.author))
            .chain(
                page.threads
                    .iter_mut()
                    .flat_map(|t| std::iter::once(&mut t.root).chain(&mut t.replies))
                    .map(|c| &mut c.author),
            );
        for author in authors {
            *author = HIDDEN.to_string();
        }
    }
    if let Some(preview) = &mut review.feedback.preview {
        for label in &mut preview.source_labels {
            hide_author(label);
            hide(label);
        }
        // Quoted comment lines start with `>`, so only the headers name an author.
        preview.quoted_text = preview
            .quoted_text
            .split('\n')
            .map(|line| {
                let mut line = line.to_string();
                if line.starts_with("Source: ") {
                    hide_author(&mut line);
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n");
        hide(&mut preview.quoted_text);
    }
}

/// Hides the login after the first " by " of a feedback source label. Logins have no spaces.
fn hide_author(label: &mut String) {
    if let Some(at) = label.find(" by ") {
        let start = at + " by ".len();
        let end = label[start..].find(' ').map_or(label.len(), |n| start + n);
        label.replace_range(start..end, HIDDEN);
    }
}

fn starts(rest: &[char], prefix: &str) -> bool {
    let mut rest = rest.iter();
    prefix
        .chars()
        .all(|p| rest.next().is_some_and(|c| c.eq_ignore_ascii_case(&p)))
}

fn is_local(c: char) -> bool {
    c.is_alphanumeric() || "._%+-".contains(c)
}

/// Where the domain of an email that starts at `from` ends, if there is one.
fn domain_end(chars: &[char], from: usize) -> Option<usize> {
    let mut end = from;
    while end < chars.len() && (chars[end].is_alphanumeric() || "-.".contains(chars[end])) {
        end += 1;
    }
    while end > from && chars[end - 1] == '.' {
        end -= 1;
    }
    let domain: String = chars[from..end].iter().collect();
    let (_, top) = domain.rsplit_once('.')?;
    (top.len() >= 2 && top.chars().all(char::is_alphabetic)).then_some(end)
}

/// Whether a drive, network, home, or Unix folder path begins at `i`.
fn path_starts(chars: &[char], i: usize) -> bool {
    let rest = &chars[i..];
    let prev = i.checked_sub(1).map(|p| chars[p]);
    let sep = |n: usize| rest.get(n).is_some_and(|c| matches!(c, '/' | '\\'));
    if prev.is_some_and(char::is_alphanumeric) {
        return false;
    }
    if (rest[0].is_ascii_alphabetic() && rest.get(1) == Some(&':') && sep(2))
        || starts(rest, r"\\")
        || starts(rest, "file://")
    {
        return true;
    }
    if prev.is_some_and(|c| !c.is_whitespace() && !"\"'`([{=".contains(c)) {
        return false;
    }
    if rest[0] == '~' {
        return sep(1);
    }
    // Two segments, so that `/help` stays.
    rest[0] == '/'
        && rest[1..]
            .iter()
            .position(|&c| c == '/' || c.is_whitespace())
            .is_some_and(|n| n > 0 && rest[n + 1] == '/')
}

fn path_end(chars: &[char], from: usize) -> usize {
    // The `?` of a `\\?\` prefix is not a terminator.
    let mut end = from + 1;
    while end < chars.len() {
        let c = chars[end];
        let next = chars.get(end + 1);
        let closes = ")]',;:".contains(c)
            && next.is_none_or(|&n| n.is_whitespace() || ")]',;:.\"".contains(n))
            // The drive colon.
            && !(c == ':' && chars[end - 1].is_ascii_alphabetic() && next == Some(&'\\'));
        let separates = c == ' ' && next.is_some_and(|&n| matches!(n, '—' | '·' | '→'));
        if closes || separates || "\"<>|\r\n".contains(c) {
            break;
        }
        end += 1;
    }
    end
}

#[cfg(test)]
mod tests {
    use super::{HIDDEN, mask_review_messages, mask_text};
    use crate::state::GuiState;
    use zeal_protocol::{
        BackendKind, DiscussionPage, FeedbackPreview, IssueComment, PendingPullPreview, PullIntent,
        PullKey, PullMergeMethod, PullMutationOutcome, RequestedReviewer, ReviewComment,
        ReviewTarget, ReviewThread, SubmittedReview,
    };

    #[test]
    fn privacy_mode_numbers_projects_without_changing_them() {
        let mut state = GuiState::new("C:/work/orchid".to_string());
        assert_eq!(state.shown_project("C:/work/orchid", "orchid"), "orchid");
        state.settings.parsed_config.privacy.mode = true;
        assert_eq!(
            state.shown_project(r"C:\work\orchid\", "orchid"),
            "Project 1"
        );
        assert_eq!(state.shown_project("C:/work/unknown", "unknown"), "Project");
        assert_eq!(state.workspace_root, "C:/work/orchid");
        // `mask_text` would stop at the bracket.
        assert_eq!(state.shown_name(r"C:\work\Acme (2025) audit"), "••••");
    }

    #[test]
    fn review_messages_hide_the_repository_and_account_but_the_target_stays() {
        let pull = PullKey {
            owner: "alexdoe".to_string(),
            repo: "atlas".to_string(),
            number: 7,
        };
        let mut state = GuiState::new("C:/work/orchid".to_string());
        state.active_session_id = Some("s1".to_string());
        let _ = state.open_pull_review(pull.clone());
        let mut review = state.active_review().cloned().expect("review is open");
        review.target = Some(ReviewTarget {
            session_id: "s1".to_string(),
            account_id: "a".to_string(),
            pull: pull.clone(),
        });
        let target = review.target.clone();
        review.mutation.preview = Some(PendingPullPreview {
            preview_id: "p".to_string(),
            session_id: "s1".to_string(),
            account_id: "a".to_string(),
            intent: PullIntent::Merge {
                pull,
                base_branch: "main".to_string(),
                expected_head_sha: "abc1234".to_string(),
                method: PullMergeMethod::Merge,
            },
            account_login: "alexdoe".to_string(),
            summary: "Merge alexdoe/atlas#7 into main via merge (head abc1234)".to_string(),
            expires_at_unix: 0,
        });
        review.mutation.last_outcome = Some(PullMutationOutcome::Rejected {
            reason: "A pull request already exists for alexdoe:fix.".to_string(),
        });
        let reviewer_url = Some("https://github.com/sam-reviewer".to_string());
        let team_url = Some("https://github.com/orgs/alexdoe/teams/core".to_string());
        let review_url =
            Some("https://github.com/alexdoe/atlas/pull/7#pullrequestreview-1".to_string());
        let comment_url =
            Some("https://github.com/alexdoe/atlas/pull/7#issuecomment-2".to_string());
        let thread_root_url =
            Some("https://github.com/alexdoe/atlas/pull/7#discussion_r3".to_string());
        let thread_reply_url =
            Some("https://github.com/alexdoe/atlas/pull/7#discussion_r4".to_string());
        review.discussion.page = Some(DiscussionPage {
            page: 1,
            per_page: 20,
            has_more: false,
            truncated: false,
            requested_reviewers: vec![
                RequestedReviewer::User {
                    login: "sam-reviewer".to_string(),
                    safe_url: reviewer_url.clone(),
                },
                RequestedReviewer::Team {
                    name: "Core Team".to_string(),
                    slug: "core-team".to_string(),
                    safe_url: team_url.clone(),
                },
            ],
            reviews: vec![SubmittedReview {
                id: 1,
                author: "sam".to_string(),
                state: "APPROVED".to_string(),
                body: "Looks good".to_string(),
                submitted_at: None,
                dismissed: false,
                safe_url: review_url.clone(),
            }],
            issue_comments: vec![IssueComment {
                id: 2,
                author: "sam-reviewer".to_string(),
                body: "Please check edge cases".to_string(),
                created_at: None,
                updated_at: None,
                safe_url: comment_url.clone(),
            }],
            threads: vec![ReviewThread {
                root: ReviewComment {
                    id: 3,
                    in_reply_to_id: None,
                    author: "sam-reviewer".to_string(),
                    body: "Root comment".to_string(),
                    path: "src/lib.rs".to_string(),
                    line: Some(10),
                    original_line: Some(10),
                    outdated: false,
                    created_at: None,
                    safe_url: thread_root_url.clone(),
                },
                replies: vec![ReviewComment {
                    id: 4,
                    in_reply_to_id: Some(3),
                    author: "sam".to_string(),
                    body: "Reply comment".to_string(),
                    path: "src/lib.rs".to_string(),
                    line: Some(10),
                    original_line: Some(10),
                    outdated: false,
                    created_at: None,
                    safe_url: thread_reply_url.clone(),
                }],
            }],
        });
        review.discussion.message = Some("No access to alexdoe/atlas".to_string());
        review.feedback.preview = Some(FeedbackPreview {
            preview_id: "fp-1".to_string(),
            target: target.clone().expect("review target"),
            head_sha: "abc1234".to_string(),
            destination_session_id: "s1".to_string(),
            destination_backend: BackendKind::Claude,
            destination_model: None,
            quoted_text: "Source: alexdoe/atlas#7 @ abc1234 — Review by sam (APPROVED)\n\
                          > Approved by design"
                .to_string(),
            source_labels: vec![
                "Conversation comment by sam-reviewer".to_string(),
                "Inline comment by sam on src/lib.rs:10".to_string(),
            ],
            disclosure: "Selected feedback will be sent to the agent.".to_string(),
            truncated: false,
            expires_at_unix: 0,
        });
        mask_review_messages(&mut review);

        let preview = review.mutation.preview.expect("preview");
        assert_eq!(
            preview.summary,
            "Merge ••••#7 into main via merge (head abc1234)"
        );
        assert_eq!(preview.account_login, HIDDEN);
        assert_eq!(
            review.mutation.last_outcome,
            Some(PullMutationOutcome::Rejected {
                reason: "A pull request already exists for ••••:fix.".to_string(),
            })
        );
        assert_eq!(review.target, target);

        let page = review.discussion.page.expect("discussion page");
        assert_eq!(
            page.requested_reviewers,
            vec![
                RequestedReviewer::User {
                    login: HIDDEN.to_string(),
                    safe_url: reviewer_url,
                },
                RequestedReviewer::Team {
                    name: HIDDEN.to_string(),
                    slug: HIDDEN.to_string(),
                    safe_url: team_url,
                },
            ]
        );
        assert_eq!(page.reviews[0].id, 1);
        assert_eq!(page.reviews[0].author, HIDDEN);
        assert_eq!(page.reviews[0].safe_url, review_url);
        assert_eq!(page.issue_comments[0].id, 2);
        assert_eq!(page.issue_comments[0].author, HIDDEN);
        assert_eq!(page.issue_comments[0].safe_url, comment_url);
        assert_eq!(page.threads[0].root.id, 3);
        assert_eq!(page.threads[0].root.author, HIDDEN);
        assert_eq!(page.threads[0].root.safe_url, thread_root_url);
        assert_eq!(page.threads[0].replies[0].id, 4);
        assert_eq!(page.threads[0].replies[0].author, HIDDEN);
        assert_eq!(page.threads[0].replies[0].safe_url, thread_reply_url);

        let disc_msg = review.discussion.message.expect("discussion message");
        assert!(!disc_msg.contains("alexdoe/atlas"), "got: {disc_msg}");

        let feedback_preview = review.feedback.preview.expect("feedback preview");
        assert_eq!(feedback_preview.preview_id, "fp-1");
        assert_eq!(
            feedback_preview.source_labels,
            vec![
                format!("Conversation comment by {HIDDEN}"),
                format!("Inline comment by {HIDDEN} on src/lib.rs:10"),
            ]
        );
        assert!(
            !feedback_preview.quoted_text.contains("alexdoe")
                && !feedback_preview.quoted_text.contains("sam"),
            "got: {}",
            feedback_preview.quoted_text
        );
        // Only the attribution is hidden, not the quoted comment.
        assert!(
            feedback_preview
                .quoted_text
                .ends_with("> Approved by design")
        );
    }

    #[test]
    fn hides_identifying_values_and_keeps_other_text() {
        for secret in [
            r"C:\Users\Alex Doe\code\atlas\src",
            "c:/Users/alex/atlas",
            r"\\nas\alex\atlas",
            r"\\?\C:\Users\alex",
            "/home/alex/atlas",
            "~/atlas/notes.md",
            "alex.doe+work@example.co.uk",
            "https://github.com/alexdoe/atlas/pull/12",
        ] {
            for text in [
                secret.to_string(),
                format!("Signed in ({secret}), ready"),
                format!("\"{secret}\""),
            ] {
                let shown = mask_text(&text);
                let lower = shown.to_lowercase();
                assert!(
                    !lower.contains("alex") && !lower.contains("atlas"),
                    "{text} -> {shown}"
                );
            }
        }
        assert_eq!(
            mask_text(r"Cannot open C:\Users\alex\a.txt, try again"),
            "Cannot open ••••, try again"
        );
        for plain in [
            "Run /review or /help",
            "and/or 3/4",
            "src/views/mod.rs",
            "Opus 5 @ high",
            "@zeal review",
            "https://example.com/docs",
            "Café ✓ ready",
        ] {
            assert_eq!(mask_text(plain), plain);
        }
    }
}
