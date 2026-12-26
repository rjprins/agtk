//! The last prompt sent to a session, shown under its name in the header.

use super::turn_end_ui::PromptSender;
use super::*;

impl Workspace {
    /// A line typed into the terminal, reconstructed from keystrokes.
    pub(super) fn record_typed_input(&self, id: &str, input: String, sender: PromptSender) {
        self.note_prompt_sender(id, sender);
        let hooked = self.sessions.borrow().get(id).is_some_and(|session| {
            // Images pasted in the reader went with this line.
            if let Some(reader) = &session.reader {
                reader.message_sent();
            }
            session.hook_signal.is_some()
        });
        // Keystrokes are a guess: cursor motion and completions are invisible
        // here. Once an agent hook has reported, the hook delivers the prompt.
        // What agtk sends on its own passes here too, and answers nothing. An
        // answer from the box of an ask has closed that one.
        if matches!(sender, PromptSender::User | PromptSender::Control) {
            self.note_typed_answer(id, &input);
        }
        if !hooked {
            self.record_submitted_prompt(id, input);
        }
        self.mark_agent_busy(id);
    }

    /// A prompt as the agent's hook or log reported it.
    pub(super) fn record_submitted_prompt(&self, id: &str, prompt: String) {
        if let Some(session) = self.sessions.borrow_mut().get_mut(id) {
            session.last_prompt = Some(prompt);
        }
        if self.selected_session_id().as_deref() == Some(id) {
            self.render_last_prompt(Some(id));
        }
    }

    pub(super) fn render_last_prompt(&self, id: Option<&str>) {
        let sessions = self.sessions.borrow();
        let last_prompt = id
            .and_then(|id| sessions.get(id))
            .and_then(|session| session.last_prompt.as_deref());
        // The subtitle is one line; hovering it shows the full prompt.
        let last_line =
            last_prompt.map(|input| input.split_whitespace().collect::<Vec<_>>().join(" "));
        self.context_last_input
            .set_text(last_line.as_deref().unwrap_or("(none yet)"));
        self.content_title
            .set_tooltip_text(last_prompt.map(str::trim));
    }
}
