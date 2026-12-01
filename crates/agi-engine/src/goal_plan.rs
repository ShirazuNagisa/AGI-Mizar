//! The goal and todo list a session is working through.
//!
//! DSH exposes both as session projections, which is why they live in the
//! engine's optional half rather than in the core model: an adapter that has no
//! projection model answers with an empty [`GoalPlan`] and the phone draws
//! nothing, which is the same thing it does for a session that never had a goal.
//!
//! ### Why the timestamps are in here
//!
//! A goal card shows "rounds started" and how long the goal has been alive, and
//! those are not fields on the goal snapshot itself: DSH folds them out of the
//! `goal/change` record. They travel with the goal rather than in a second RPC
//! so one read is one answer, and a value the engine cannot find is `0` rather
//! than a guessed date.
//!
//! ### Enums are strings
//!
//! `phase` and a step's `status` are passed through as written. DSH owns their
//! vocabularies (`active` / `paused` / `blocked` / `complete`,
//! `pending` / `in_progress` / `completed`), and a client that meets a phase
//! this build has never heard of should render it as text, not fail a decode.

use serde::{Deserialize, Serialize};

/// One session's goal and plan, either of which may be absent.
///
/// Empty is a valid answer: a session with no goal and no todo list returns
/// `goal: null, plan: null`, and so does an engine without projections.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalPlan {
    pub goal: Option<Goal>,
    pub plan: Option<Plan>,
}

/// One durable goal, with the lifecycle facts folded beside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Goal {
    /// Stable goal identity.
    pub id: String,
    /// Positive revision; every durable mutation increments it.
    pub revision: i64,
    /// Human-requested completion objective.
    pub objective: String,
    /// `active` | `paused` | `blocked` | `complete`.
    pub phase: String,
    /// Non-empty explanation, present while the goal is blocked.
    pub blocked_reason: Option<String>,
    /// Highest admitted round number for this goal.
    pub rounds_started: i64,
    /// Total admitted goal-round cap.
    pub max_goal_rounds: i64,
    /// Epoch milliseconds of the create mutation.
    pub created_at: i64,
    /// Epoch milliseconds of the latest mutation.
    pub updated_at: i64,
}

/// The agent's current whole todo list, as a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub steps: Vec<PlanStep>,
}

/// One line of the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    /// What this task is: a short imperative line.
    pub content: String,
    /// `pending` | `in_progress` | `completed`.
    pub status: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_empty_plan_serialises_to_the_two_null_arms() {
        // Both keys are always present: the phone decodes them as optional, and
        // a missing key reads as an old host rather than as "nothing here".
        let wire = serde_json::to_value(GoalPlan::default()).unwrap();
        assert_eq!(wire, json!({ "goal": null, "plan": null }));
        assert!(GoalPlan::default().goal.is_none());
        assert!(GoalPlan::default().plan.is_none());
    }

    #[test]
    fn a_goal_serialises_with_the_keys_the_app_decodes() {
        let goal = Goal {
            id: "g1".to_string(),
            revision: 1,
            objective: "ship it".to_string(),
            phase: "active".to_string(),
            blocked_reason: None,
            rounds_started: 0,
            max_goal_rounds: 12,
            created_at: 1_796_000_000_000,
            updated_at: 1_796_000_000_000,
        };
        let wire = serde_json::to_value(&goal).unwrap();
        // Sorted, because a JSON object's member order carries no meaning and
        // `serde_json`'s map keeps its own. What the phone needs is the set of
        // names and their spelling, not the order they were written in.
        let mut keys: Vec<&str> = wire
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "blockedReason",
                "createdAt",
                "id",
                "maxGoalRounds",
                "objective",
                "phase",
                "revision",
                "roundsStarted",
                "updatedAt",
            ]
        );
        assert!(wire["blockedReason"].is_null());
        assert_eq!(wire["maxGoalRounds"], 12);
    }
}
