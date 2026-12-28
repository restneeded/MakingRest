//! What a run records and says: its event log, the person's messages, and tool answers.

use super::*;

impl<'a> Supervisor<'a> {
    pub(super) fn event(&mut self, kind: EventKind, data: Value) -> Result<u64, SupervisorError> {
        Ok(self.log.append(kind, data)?)
    }

    /// Logs the memory events capture returned.
    pub(super) fn memory_events(&mut self, events: Vec<Value>) -> Result<(), SupervisorError> {
        for data in events {
            self.event(EventKind::Memory, data)?;
        }
        Ok(())
    }

    /// The project id behind this run's scope, None for a global scope.
    pub(super) fn project_key(&self) -> Option<String> {
        match &self.scope {
            Scope::Project(id) => Some(id.clone()),
            Scope::Global | Scope::Game(_) => None,
        }
    }

    /// The description of the run's most recent actions, oldest first.
    pub(super) fn recent_descriptions(&self) -> Vec<String> {
        self.state
            .recent
            .iter()
            .map(|a| a.description.clone())
            .collect()
    }

    pub(super) fn run_evidence(&self, seq: u64) -> Vec<Evidence> {
        let mut evidence = vec![Evidence::Event(seq), Evidence::Run(self.run_id.clone())];
        if let Some(hash) = &self.step_screen {
            evidence.push(Evidence::ScreenshotHash(hash.clone()));
        }
        evidence
    }

    pub(super) fn stop_requested(&self) -> bool {
        self.stop.as_ref().is_some_and(StopSignal::is_stopped)
            || self
                .desktop
                .as_deref()
                .is_some_and(|d| d.stop_signal().is_stopped())
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.prior_elapsed + self.session_start.elapsed()
    }

    pub(super) fn max_wall(&self) -> Duration {
        Duration::from_secs(self.contract.max_wall_secs)
    }

    /// Where the person's messages to this run wait. An executor inside the planner's
    /// process shares its run folder, so it has a box of its own there; the planner's
    /// messages stay the planner's.
    pub(super) fn message_box(&self) -> Option<PathBuf> {
        let dir = self.settings.run_dir.clone()?;
        match &self.settings.executor_of {
            Some(of)
                if dir
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy() == of.run) =>
            {
                Some(inbox::executor_box(&dir, of.number))
            }
            _ => Some(dir),
        }
    }

    /// Adds a user message from the runtime, logged first so a resume sees it too.
    pub(super) fn say(&mut self, from: &str, text: String) -> Result<(), SupervisorError> {
        self.event(EventKind::UserMessage, json!({"from": from, "text": text}))?;
        if from == "runtime" {
            self.runtime_messages.push(self.messages.len());
        }
        self.messages.push(Message::user(text));
        Ok(())
    }

    /// Brings the messages the person queued into the conversation. Each is logged
    /// first, so a resume sees it too.
    pub(super) fn take_messages(&mut self) -> Result<(), SupervisorError> {
        let Some(dir) = self.message_box() else {
            return Ok(());
        };
        let queued = inbox::take(&dir);
        if queued.is_empty() {
            return Ok(());
        }
        for message in queued {
            let text = format!(
                "The person sent you a message:\n\n{}\n\nRead it and change course if it asks you to. If it is a question, answer in a short plain reply, then carry on with the goal.",
                message.text
            );
            let seq = self.event(
                EventKind::UserMessage,
                json!({
                    "from": "user",
                    "text": text,
                    "say": message.text,
                    "inbox_id": message.id,
                    "sent_ms": message.at_ms,
                }),
            )?;
            self.messages.push(Message::user(text));
            self.state
                .person_messages
                .push(flatten(&message.text, PERSON_MESSAGE_CHARS));
            let extra = self
                .state
                .person_messages
                .len()
                .saturating_sub(PERSON_MESSAGES_KEPT);
            self.state.person_messages.drain(..extra);
            let project = self.project_key();
            let last_action = self.state.recent.back().map(|a| a.description.clone());
            let shown = self.state.shown.clone();
            let mut ctx = Ctx {
                store: &mut *self.memory,
                run_id: &self.run_id,
                project_id: project.as_deref(),
                game_id: self.state.game_id.as_deref(),
                target_hash: self.state.target_hash.as_deref(),
                step: self.steps,
                seq,
                switches: self.settings.memory,
            };
            let (events, helped) = self.state.capture.on_person_message(
                &mut ctx,
                &message.text,
                last_action.as_deref(),
                &shown,
            )?;
            apply_feedback(&mut self.state.feedback, &helped, true, true);
            self.memory_events(events)?;
        }
        self.stage_follow_up();
        self.answering_person = true;
        // The goal has moved, so the audit's patience starts over.
        self.state.audit_rejections = 0;
        self.state.early_audits = 0;
        self.save()
    }

    pub(super) fn flush_notes(&mut self) -> Result<(), SupervisorError> {
        if self.pending_notes.is_empty() && self.pending_images.is_empty() {
            return Ok(());
        }
        let mut text = std::mem::take(&mut self.pending_notes).join("\n\n");
        let images = std::mem::take(&mut self.pending_images);
        if images.is_empty() {
            return self.say("runtime", text);
        }
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        let files: Vec<String> = images
            .iter()
            .map(|i| i.path.display().to_string())
            .collect();
        text.push_str(&format!(
            "{SCREENSHOT_MARK} {} from this step: {}",
            if images.len() == 1 {
                "Screenshot"
            } else {
                "Screenshots"
            },
            files.join(", ")
        ));
        self.event(
            EventKind::UserMessage,
            json!({"from": "runtime", "text": text, "image_files": files}),
        )?;
        self.runtime_messages.push(self.messages.len());
        self.messages.push(Message::user_with_images(
            text,
            images.iter().map(ScreenImage::data_url).collect(),
        ));
        Ok(())
    }

    /// Logs a tool result and adds it to the conversation. Returns its log sequence.
    pub(super) fn answer(
        &mut self,
        step: u32,
        call: &ToolCall,
        ok: bool,
        content: &str,
        extra: Value,
    ) -> Result<u64, SupervisorError> {
        let mut data = json!({
            "step": step, "id": call.id, "name": call.name, "ok": ok, "content": content,
        });
        if let (Some(map), Value::Object(more)) = (data.as_object_mut(), extra) {
            map.extend(more);
        }
        let seq = self.event(EventKind::ToolResult, data)?;
        self.messages
            .push(Message::tool_outcome(&call.id, content, ok));
        self.tool_calls += 1;
        self.last_answer = Some((call.id.clone(), ok));
        Ok(seq)
    }

    /// Whether the last call answered is `id` and it failed.
    pub(super) fn answered_badly(&self, id: &str) -> bool {
        self.last_answer
            .as_ref()
            .is_some_and(|(last, ok)| last == id && !ok)
    }

    pub(super) fn log_call(&mut self, step: u32, call: &ToolCall) -> Result<u64, SupervisorError> {
        self.event(
            EventKind::ToolCall,
            json!({"step": step, "id": call.id, "name": call.name, "arguments": call.arguments}),
        )
    }
}
