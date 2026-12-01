//! Folding DSH's `goal` and `todos` projections into the shared [`GoalPlan`].
//!
//! Both values arrive in the same `session/projections` answer the other panels
//! already read, so this module is pure: a `values` object goes in, a
//! [`GoalPlan`] comes out. That is what lets the interesting shapes be tests
//! instead of a live host — the goal projection is an envelope with the
//! lifecycle facts beside the snapshot, while an older host may hand over the
//! snapshot alone.
//!
//! ### The two goal shapes
//!
//! A current host answers:
//!
//! ```json
//! { "goal": { "goal": { "id": "…", "revision": 1, "objective": "…",
//!                       "phase": "active", "maxGoalRounds": 12 },
//!             "roundsStarted": 0, "createdAt": 1796000000000,
//!             "updatedAt": 1796000000000 } }
//! ```
//!
//! where the inner object is the `GoalSnapshot` from a `goal/change` record and
//! the outer one is the projection's fold of its metadata. An older or partial
//! answer may put the snapshot at the top level; both are read, and the
//! metadata is taken wherever it is found.

use agi_engine::{Goal, GoalPlan, Plan, PlanStep};
use serde_json::Value;

/// Read a goal and a plan from one `session/projections` `values` object.
pub fn from_values(values: &Value) -> GoalPlan {
    GoalPlan {
        goal: values.get("goal").and_then(goal_of),
        plan: values.get("todos").and_then(plan_of),
    }
}

/// Map one `goal` projection value.
///
/// `null` is the normal "no goal" answer (before the first create and after a
/// clear tombstone), and an object without an identity is not a goal either.
fn goal_of(value: &Value) -> Option<Goal> {
    if value.is_null() {
        return None;
    }
    // The snapshot is nested on a current host and flat on an older one. The
    // presence of `id` is the discriminator: a projection envelope has no `id`
    // of its own.
    let snapshot = value
        .get("goal")
        .filter(|inner| inner.get("id").is_some())
        .unwrap_or(value);
    if !snapshot.is_object() {
        return None;
    }

    let id = string_field(snapshot, "id")?;
    let objective = string_field(snapshot, "objective")?;
    let phase = string_field(snapshot, "phase")?;
    let revision = snapshot.get("revision").and_then(Value::as_i64)?;

    Some(Goal {
        id,
        revision,
        objective,
        phase,
        blocked_reason: blocked_reason(snapshot.get("blockedReason")),
        // The envelope carries these; a flat snapshot may carry them too, and a
        // host that answers neither leaves them at zero rather than inventing a
        // date. `values.get("goal")` and `snapshot` are the same object in that
        // case, so the lookup is the same line.
        rounds_started: integer_field(value, snapshot, "roundsStarted"),
        max_goal_rounds: snapshot
            .get("maxGoalRounds")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        created_at: integer_field(value, snapshot, "createdAt"),
        updated_at: integer_field(value, snapshot, "updatedAt"),
    })
}

/// Read a lifecycle integer from the envelope first, then from the snapshot.
fn integer_field(envelope: &Value, snapshot: &Value, key: &str) -> i64 {
    envelope
        .get(key)
        .or_else(|| snapshot.get(key))
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

/// A non-empty string field.
fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// A blocked reason as the one line a card can draw.
///
/// DSH sends `{code, message}`; the message is the part written for a person,
/// and the code is the fallback for a record whose message was empty. A host
/// that already flattened it to a string is accepted as-is.
fn blocked_reason(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => {
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_string())
        }
        Value::Object(_) => value
            .and_then(|reason| string_field(reason, "message"))
            .or_else(|| value.and_then(|reason| string_field(reason, "code"))),
        _ => None,
    }
}

/// Map the `todos` projection into a plan.
///
/// `null` and `[]` both mean "there is nothing to draw" — DSH resets the
/// projection to `null` at the start of every turn, and an empty list is the
/// same statement. An entry without a content or a status is dropped rather
/// than guessed at; if every entry is malformed the plan is absent.
fn plan_of(value: &Value) -> Option<Plan> {
    let entries = value.as_array()?;
    let steps: Vec<PlanStep> = entries
        .iter()
        .filter_map(|entry| {
            Some(PlanStep {
                content: string_field(entry, "content")?,
                status: string_field(entry, "status")?,
            })
        })
        .collect();
    (!steps.is_empty()).then_some(Plan { steps })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_envelope_a_current_host_composes() {
        // Copied from the projection's own schema: the snapshot is nested, and
        // the lifecycle facts sit beside it.
        let values = json!({
            "goal": {
                "goal": {
                    "id": "goal-1",
                    "revision": 3,
                    "objective": "Ship the goal card",
                    "phase": "active",
                    "maxGoalRounds": 12,
                },
                "roundsStarted": 4,
                "createdAt": 1_796_000_000_000i64,
                "updatedAt": 1_796_000_100_000i64,
            }
        });
        let plan = from_values(&values);
        let goal = plan.goal.expect("the goal was not read");
        assert_eq!(goal.id, "goal-1");
        assert_eq!(goal.revision, 3);
        assert_eq!(goal.objective, "Ship the goal card");
        assert_eq!(goal.phase, "active");
        assert_eq!(goal.blocked_reason, None);
        assert_eq!(goal.rounds_started, 4);
        assert_eq!(goal.max_goal_rounds, 12);
        assert_eq!(goal.created_at, 1_796_000_000_000);
        assert_eq!(goal.updated_at, 1_796_000_100_000);
        assert_eq!(plan.plan, None);
    }

    #[test]
    fn reads_a_flat_snapshot_too() {
        // An older/partial answer may hand over the GoalSnapshot itself.
        let values = json!({
            "goal": {
                "id": "g",
                "revision": 1,
                "objective": "o",
                "phase": "paused",
                "maxGoalRounds": 3,
                "roundsStarted": 2,
                "createdAt": 10,
                "updatedAt": 20,
            }
        });
        let goal = from_values(&values).goal.unwrap();
        assert_eq!(goal.phase, "paused");
        assert_eq!(goal.rounds_started, 2);
        assert_eq!(goal.created_at, 10);
    }

    #[test]
    fn a_blocked_reason_is_the_human_message() {
        let values = json!({
            "goal": {
                "goal": {
                    "id": "g", "revision": 2, "objective": "o", "phase": "blocked",
                    "blockedReason": {"code": "needs-input", "message": "Answer the question"},
                    "maxGoalRounds": 1,
                },
                "roundsStarted": 0, "createdAt": 0, "updatedAt": 0,
            }
        });
        assert_eq!(
            from_values(&values).goal.unwrap().blocked_reason.as_deref(),
            Some("Answer the question")
        );

        // A flattened string, and the code as the last resort.
        let flat = json!({"goal": {"id": "g", "revision": 2, "objective": "o",
            "phase": "blocked", "blockedReason": "waiting", "maxGoalRounds": 1}});
        assert_eq!(
            from_values(&flat).goal.unwrap().blocked_reason.as_deref(),
            Some("waiting")
        );
        let code_only = json!({"goal": {"id": "g", "revision": 2, "objective": "o",
            "phase": "blocked", "blockedReason": {"code": "halted"}, "maxGoalRounds": 1}});
        assert_eq!(
            from_values(&code_only)
                .goal
                .unwrap()
                .blocked_reason
                .as_deref(),
            Some("halted")
        );
    }

    #[test]
    fn a_goal_without_an_identity_or_phase_is_not_a_goal() {
        // Half a goal is not a smaller goal: the card would have a title and
        // nothing to act on, so the honest answer is "no goal".
        for broken in [
            json!({"goal": {"revision": 1, "objective": "o", "phase": "active"}}),
            json!({"goal": {"id": "g", "revision": 1, "objective": "", "phase": "active"}}),
            json!({"goal": {"id": "g", "revision": 1, "objective": "o"}}),
            json!({"goal": "not-an-object"}),
            json!({"goal": null}),
            json!({}),
        ] {
            assert_eq!(from_values(&broken).goal, None, "read {broken}");
        }
    }

    #[test]
    fn missing_lifecycle_facts_are_zero_not_a_guess() {
        let values =
            json!({"goal": {"id": "g", "revision": 1, "objective": "o", "phase": "active"}});
        let goal = from_values(&values).goal.unwrap();
        assert_eq!(goal.rounds_started, 0);
        assert_eq!(goal.max_goal_rounds, 0);
        assert_eq!(goal.created_at, 0);
        assert_eq!(goal.updated_at, 0);
    }

    #[test]
    fn reads_the_todo_list_as_plan_steps() {
        let values = json!({
            "todos": [
                {"content": "Read the code", "status": "completed"},
                {"content": "Write the RPC", "status": "in_progress"},
                {"content": "Test it", "status": "pending"},
            ]
        });
        let plan = from_values(&values).plan.expect("the plan was not read");
        let rows: Vec<(&str, &str)> = plan
            .steps
            .iter()
            .map(|step| (step.content.as_str(), step.status.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("Read the code", "completed"),
                ("Write the RPC", "in_progress"),
                ("Test it", "pending"),
            ]
        );
        assert_eq!(from_values(&values).goal, None);
    }

    #[test]
    fn no_todos_is_no_plan() {
        // `null` before the first write and after every turn start, and `[]` as
        // the agent clearing the list: both mean "draw nothing".
        for empty in [json!({"todos": null}), json!({"todos": []}), json!({})] {
            assert_eq!(from_values(&empty).plan, None, "read {empty}");
        }
        // Malformed rows are dropped; all-malformed is still no plan.
        assert_eq!(
            from_values(&json!({"todos": [{"content": "x"}]})).plan,
            None
        );
    }

    #[test]
    fn the_wire_names_match_what_the_app_decodes() {
        let values = json!({
            "goal": {
                "goal": {"id": "g", "revision": 1, "objective": "o", "phase": "active",
                         "maxGoalRounds": 5},
                "roundsStarted": 2, "createdAt": 100, "updatedAt": 200,
            },
            "todos": [{"content": "step", "status": "pending"}],
        });
        let wire = serde_json::to_value(from_values(&values)).unwrap();
        assert_eq!(
            wire,
            json!({
                "goal": {
                    "id": "g",
                    "revision": 1,
                    "objective": "o",
                    "phase": "active",
                    "blockedReason": null,
                    "roundsStarted": 2,
                    "maxGoalRounds": 5,
                    "createdAt": 100,
                    "updatedAt": 200,
                },
                "plan": {"steps": [{"content": "step", "status": "pending"}]},
            })
        );
    }
}
