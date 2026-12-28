//! Keeping requests within what the model takes: size estimates, image limits, and recovery
//! after a provider refuses one.

use super::*;

impl<'a> Supervisor<'a> {
    pub(super) fn estimate_tokens(&self) -> usize {
        estimate_request(&self.messages, &self.specs).max(self.reported_tokens)
    }

    /// Sets the desktop's image switch for this run's model and keeps the conversation's
    /// pictures within what the model takes: none for a text only model, and the newest
    /// few, shrunk, for one with limits.
    pub(super) fn fit_images_to_model(&mut self) {
        let takes = self.model.capabilities().images && !self.text_only;
        if let Some(desktop) = self.desktop.as_deref_mut() {
            desktop.set_images(takes);
        }
        if !takes {
            strip_images(&mut self.messages, 0);
        } else if let Some(limit) = self.image_limit {
            fit_images(&mut self.messages, limit);
        }
    }

    /// After a provider refused a request because of its images: the first time, with the
    /// limits the refusal names, the pictures are cut down to them; otherwise, or if that
    /// is refused too, the run goes on without images. What was learned is kept for the
    /// next run of the same model. True when the request should be sent again.
    pub(super) fn recover_from_images(&mut self, message: &str) -> Result<bool, SupervisorError> {
        let has_images = self.messages.iter().any(Message::has_images);
        if !has_images || !crate::quirks::refused_images(message) || self.image_retries >= 2 {
            return Ok(false);
        }
        self.image_retries += 1;
        let model = self.model.name().to_string();
        let limit = crate::quirks::image_limit_in(message);
        let (what, learned) = match limit {
            Some(limit) if self.image_retries == 1 && self.image_limit.is_none() => {
                self.image_limit = Some(limit);
                fit_images(&mut self.messages, limit);
                (
                    format!(
                        "kept to {} pictures of at most {} pixels and {} KB",
                        limit.max_images,
                        limit.max_side,
                        limit.max_bytes / 1024
                    ),
                    crate::quirks::ModelQuirks {
                        image_limit: Some(limit),
                        ..Default::default()
                    },
                )
            }
            _ => {
                self.text_only = true;
                strip_images(&mut self.messages, 0);
                if let Some(desktop) = self.desktop.as_deref_mut() {
                    desktop.set_images(false);
                }
                self.pending_notes.push(
                    "This model does not take the pictures sent so far, so screenshots are saved but no longer shown to you. Read windows with ui_tree instead.".into(),
                );
                (
                    "dropped: the model takes none".to_string(),
                    crate::quirks::ModelQuirks {
                        no_images: true,
                        ..Default::default()
                    },
                )
            }
        };
        if let Some(dir) = self.quirks_dir.as_deref() {
            crate::quirks::update(dir, &model, |q| {
                q.no_images |= learned.no_images;
                if learned.image_limit.is_some() {
                    q.image_limit = learned.image_limit;
                }
            });
        }
        self.event(
            EventKind::ModelError,
            json!({"step": self.steps, "message": flatten(message, 300), "retrying": true, "images": what}),
        )?;
        Ok(true)
    }

    /// After a provider said a request was longer than the model takes: the window it
    /// names, or three quarters of what was sent, becomes the compaction limit for this
    /// run and is kept for the next, and the conversation is compacted now.
    pub(super) fn shrink_to_window(
        &mut self,
        message: &str,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let sent = self.estimate_tokens();
        let window = crate::quirks::window_in(message)
            .map(|w| w as usize)
            .unwrap_or(sent * 3 / 4)
            .max(1_000);
        self.settings.compact_at_tokens =
            compaction_threshold(self.settings.compact_at_tokens, Some(window));
        if let Some(dir) = self.quirks_dir.as_deref() {
            let model = self.model.name().to_string();
            crate::quirks::update(dir, &model, |q| {
                let known = q.context_window.unwrap_or(u32::MAX);
                q.context_window = Some(known.min(window as u32));
            });
        }
        self.event(
            EventKind::ModelError,
            json!({"step": self.steps, "message": flatten(message, 300), "retrying": true, "window": window}),
        )?;
        self.maybe_compact(CompactMode::TooLong)
    }
}

/// The newest readable reasoning in the conversation, cut to its last
/// `BRIEF_REASONING_CHARS` characters, the note that says so included.
pub(super) fn last_reasoning(messages: &[Message]) -> Option<String> {
    let text = messages
        .iter()
        .rev()
        .filter_map(|m| m.reasoning.as_ref()?.text.as_deref())
        .map(str::trim)
        .find(|t| !t.is_empty())?;
    let count = text.chars().count();
    if count <= BRIEF_REASONING_CHARS {
        return Some(text.to_string());
    }
    let keep = BRIEF_REASONING_CHARS - REASONING_CUT.chars().count();
    let kept: String = text.chars().skip(count - keep).collect();
    Some(format!("{REASONING_CUT}{kept}"))
}

/// True when the person asked for a compaction and the run is between steps, using the
/// request up. While a step is being sent again or a tool call has no result, the request
/// stays on disk for the next clean boundary.
pub(super) fn take_manual_compaction(
    run_dir: Option<&Path>,
    messages: &[Message],
    same_step_retry: bool,
) -> bool {
    !same_step_retry
        && unanswered_calls(messages).is_empty()
        && run_dir.is_some_and(inbox::take_compact_request)
}

/// Once more than `KEEP_SCREENSHOTS + SCREENSHOT_BATCH` screenshot messages still hold
/// their images, replaces the images in all but the last `KEEP_SCREENSHOTS` with a note.
/// Changes nothing while a tool call has no result, since the reasoning behind an open
/// call has to go back as it came.
///
/// The provider signs the reasoning it sends back against everything before it, so
/// after an earlier message changes, the reasoning in later replies no longer checks
/// out and Claude refuses the request. That reasoning is dropped here. Reasoning from
/// before the first changed message stays, since what came before it is unchanged.
pub(super) fn prune_screenshots(messages: &mut [Message]) {
    if !unanswered_calls(messages).is_empty() {
        return;
    }
    let is_shot =
        |m: &Message| m.role == Role::User && m.has_images() && m.text().contains(SCREENSHOT_MARK);
    let shots: Vec<usize> = (0..messages.len())
        .filter(|&i| is_shot(&messages[i]))
        .collect();
    if shots.len() <= KEEP_SCREENSHOTS + SCREENSHOT_BATCH {
        return;
    }
    let drop = &shots[..shots.len() - KEEP_SCREENSHOTS];
    for &i in drop {
        for part in &mut messages[i].content {
            if matches!(part, ContentPart::ImageUrl(_)) {
                *part = ContentPart::Text(SCREENSHOT_DROPPED.into());
            }
        }
    }
    for message in &mut messages[drop[0]..] {
        message.reasoning = None;
    }
}

const IMAGE_DROPPED: &str = "[a picture was removed: the model does not take it]";

/// Replaces every picture but the newest `keep` with a note. Reasoning from the first
/// changed message on is dropped, for the reason `prune_screenshots` gives.
pub(super) fn strip_images(messages: &mut [Message], keep: usize) {
    let mut seen = 0usize;
    let mut first = None;
    for i in (0..messages.len()).rev() {
        for part in messages[i].content.iter_mut().rev() {
            if matches!(part, ContentPart::ImageUrl(_)) {
                seen += 1;
                if seen > keep {
                    *part = ContentPart::Text(IMAGE_DROPPED.into());
                    first = Some(i);
                }
            }
        }
    }
    if let Some(first) = first {
        for message in &mut messages[first..] {
            message.reasoning = None;
        }
    }
}

/// Keeps the newest `limit.max_images` pictures and shrinks each one that is bigger than
/// the limit allows, as a JPEG.
pub(super) fn fit_images(messages: &mut [Message], limit: crate::quirks::ImageLimit) {
    strip_images(messages, limit.max_images);
    for message in messages.iter_mut() {
        for part in &mut message.content {
            let ContentPart::ImageUrl(url) = part else {
                continue;
            };
            if let Some(smaller) = shrink_data_url(url, limit) {
                *url = smaller;
            }
        }
    }
}

/// A data URL within the limit, or None when it already is or cannot be read.
fn shrink_data_url(url: &str, limit: crate::quirks::ImageLimit) -> Option<String> {
    use base64::Engine;
    let (_, data) = url.split_once(";base64,")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    let frame = makingrest_perception::Frame::from_image_bytes(&bytes).ok()?;
    let fits = frame.width <= limit.max_side
        && frame.height <= limit.max_side
        && bytes.len() <= limit.max_bytes;
    if fits {
        return None;
    }
    let (small, _) = frame.fit_within(limit.max_side, limit.max_side);
    let mut quality = 80u8;
    let mut encoded = small.to_jpeg(quality).ok()?;
    while encoded.len() > limit.max_bytes && quality > 30 {
        quality -= 15;
        encoded = small.to_jpeg(quality).ok()?;
    }
    Some(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&encoded)
    ))
}

/// What trimming would leave of one old message, or None to leave it as it is.
fn trimmed(message: &Message) -> Option<Vec<ContentPart>> {
    if message.has_images() {
        return None;
    }
    let text = message.text();
    match message.role {
        Role::User if text.starts_with("Memory briefing") => {
            Some(vec![ContentPart::Text(BRIEFING_DROPPED.into())])
        }
        Role::Tool if text.chars().count() > TRIM_MIN_CHARS => {
            let total = text.chars().count();
            let head: String = text.chars().take(TRIM_HEAD).collect();
            let tail: String = text.chars().skip(total - TRIM_TAIL).collect();
            let cut = total - TRIM_HEAD - TRIM_TAIL;
            Some(vec![ContentPart::Text(format!(
                "{head}\n[... {cut} characters of this older output were removed to save context. Run the tool again if you need them ...]\n{tail}"
            ))])
        }
        _ => None,
    }
}

/// Shortens large tool output and drops memory briefings in all but the last
/// `TRIM_KEEP_RECENT` messages, when that frees at least `min_chars` characters. Returns
/// the characters freed, 0 when nothing changed. Reasoning from the first changed message
/// on is dropped, for the reason `prune_screenshots` gives, except in the last
/// `TRIM_KEEP_REASONING` messages. A provider that refuses what is kept gets the request
/// again without it (see `thinking_mismatch` in makingrest-models).
pub(super) fn trim_output(messages: &mut [Message], min_chars: usize) -> usize {
    let end = messages.len().saturating_sub(TRIM_KEEP_RECENT);
    // The system message and the goal stay as they are.
    let start = 2.min(end);
    let plan: Vec<(usize, Vec<ContentPart>)> = (start..end)
        .filter_map(|i| trimmed(&messages[i]).map(|content| (i, content)))
        .collect();
    let freed: usize = plan
        .iter()
        .map(|(i, content)| {
            let before = messages[*i].text().chars().count();
            let after: usize = content
                .iter()
                .map(|part| match part {
                    ContentPart::Text(t) => t.chars().count(),
                    ContentPart::ImageUrl(_) => 0,
                })
                .sum();
            before.saturating_sub(after)
        })
        .sum();
    if plan.is_empty() || freed < min_chars.max(1) {
        return 0;
    }
    let first = plan[0].0;
    for (i, content) in plan {
        messages[i].content = content;
    }
    // Only messages older than `TRIM_KEEP_RECENT` change, so `first` is below this.
    let keep_from = messages.len() - TRIM_KEEP_REASONING;
    for message in &mut messages[first..keep_from] {
        message.reasoning = None;
    }
    freed
}
