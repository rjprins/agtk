//! The board of a project without a ticket system: its agent sessions are the
//! tasks. An open session is in progress or parked, and a closed one is done.

use super::{Board, Column, ColumnKind, Task};

/// A session as the task it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTask {
    pub id: String,
    pub title: String,
    /// What the user asked first.
    pub first_prompt: String,
    /// Where the agent left it.
    pub last_message: String,
    pub facts: Vec<String>,
    pub stage: Stage,
    /// The sessions it waits for.
    pub waits_for: Vec<String>,
}

/// How far the work is. What the agent does now changes too often for a column,
/// so the color says that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    InProgress,
    Parked,
    /// Closed, last used at this time in Unix milliseconds.
    Done(u64),
}

impl Stage {
    const fn status(self) -> &'static str {
        match self {
            Self::InProgress => "in_progress",
            Self::Parked => "parked",
            Self::Done(_) => "done",
        }
    }
}

pub fn of_sessions(sessions: Vec<SessionTask>) -> Board {
    let column = |stage: Stage, title: &str, kind| Column {
        status: stage.status().to_owned(),
        title: title.to_owned(),
        kind,
    };
    let columns = vec![
        column(Stage::InProgress, "In progress", ColumnKind::Started),
        column(Stage::Parked, "Parked", ColumnKind::Later),
        column(Stage::Done(0), "Done", ColumnKind::Done),
    ];
    let tasks = sessions
        .into_iter()
        .map(|session| Task {
            status: session.stage.status().to_owned(),
            closed_at: match session.stage {
                // As wide as it gets, so the newest also sorts last as text.
                Stage::Done(at) => Some(format!("{at:020}")),
                Stage::InProgress | Stage::Parked => None,
            },
            id: session.id,
            title: session.title,
            description: session.first_prompt,
            notes: session.last_message,
            facts: session.facts,
            needs: session.waits_for,
            ..Task::default()
        })
        .collect();
    Board::new(columns, Vec::new(), tasks, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{Move, Standing};
    use std::collections::HashMap;

    fn session(id: &str, stage: Stage, waits_for: &[&str]) -> SessionTask {
        SessionTask {
            id: id.to_owned(),
            title: format!("Session {id}"),
            first_prompt: String::new(),
            last_message: String::new(),
            facts: Vec::new(),
            stage,
            waits_for: waits_for.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    #[test]
    fn sessions_are_the_tasks_of_a_project_without_a_ticket_system() {
        let board = of_sessions(vec![
            session("a", Stage::InProgress, &[]),
            session("b", Stage::InProgress, &["a", "closed long ago"]),
            session("c", Stage::Parked, &[]),
            session("d", Stage::Done(9), &[]),
            session("e", Stage::Done(10), &[]),
            session("f", Stage::InProgress, &[]),
        ]);
        let standings = HashMap::from([
            ("a".to_owned(), vec![Standing::Works]),
            ("b".to_owned(), vec![Standing::Waits(None)]),
            ("c".to_owned(), vec![Standing::Rests]),
            ("f".to_owned(), vec![Standing::Rests]),
        ]);
        let cards = board
            .cards(None, &standings)
            .into_iter()
            .map(|(column, cards)| {
                let cards = cards.into_iter().map(|card| (card.id, card.whose_move));
                (column.title.as_str(), cards.collect::<Vec<_>>())
            })
            .collect::<Vec<_>>();
        let card = |id: &str, whose_move| (id.to_owned(), whose_move);
        assert_eq!(
            cards,
            [
                (
                    "In progress",
                    vec![
                        card("a", Move::Working),
                        card("b", Move::Waiting("Waits for Session a".to_owned())),
                        card("f", Move::Waiting("Its agent has stopped".to_owned())),
                    ]
                ),
                (
                    "Parked",
                    vec![card("c", Move::Waiting("Put away for later".to_owned()))]
                ),
                ("Done", vec![card("e", Move::Done), card("d", Move::Done)]),
            ]
        );
        assert_eq!(board.holds_up("a"), 1);
    }
}
