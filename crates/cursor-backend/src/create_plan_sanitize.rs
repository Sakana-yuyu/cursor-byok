//! Go `create_plan_sanitize.go`: a CreatePlan call whose conversation
//! already has a plan loses the name it asked for — the current plan stays
//! the one being worked on. The sanitized arguments are re-marshaled the
//! way Go's `encoding/json` writes the proto struct: struct field order,
//! the snake_case json tags, zero values omitted, enums as numbers, HTML
//! escaping — which is not the protojson shape (`isProject` vs
//! `is_project` is the visible difference).

use cursor_proto::agent::v1 as agent;

use crate::model::go_json::quote;

/// Go `sanitizeCreatePlanInvocationForCurrentPlan` without the stream: the
/// replacement arguments JSON, or `None` when the call is left alone.
/// `has_current_plan` is the conversation's, as `hasCurrentPlan` computes
/// it. A decode failure is the recoverable error's text.
pub fn sanitize(args_json: &str, has_current_plan: bool) -> Result<Option<String>, String> {
    let Some(mut args) = crate::started_tool_call::create_plan_args(args_json) else {
        return Err("decode CreatePlan args failed".into());
    };
    if args.name.trim().is_empty() || !has_current_plan {
        return Ok(None);
    }
    args.name = String::new();
    Ok(Some(marshal_create_plan_args(&args)))
}

/// Go `json.Marshal(args)` on the CreatePlanArgs struct: fields in
/// declaration order, `omitempty` dropping zero values.
fn marshal_create_plan_args(args: &agent::CreatePlanArgs) -> String {
    let mut out = String::from("{");
    let mut first = true;
    let field = |out: &mut String, first: &mut bool, key: &str, value: String| {
        if !*first {
            out.push(',');
        }
        *first = false;
        out.push_str(&quote(key, true));
        out.push(':');
        out.push_str(&value);
    };
    if !args.plan.is_empty() {
        field(&mut out, &mut first, "plan", quote(&args.plan, true));
    }
    if !args.todos.is_empty() {
        field(&mut out, &mut first, "todos", marshal_todos(&args.todos));
    }
    if !args.overview.is_empty() {
        field(
            &mut out,
            &mut first,
            "overview",
            quote(&args.overview, true),
        );
    }
    if !args.name.is_empty() {
        field(&mut out, &mut first, "name", quote(&args.name, true));
    }
    if args.is_project {
        field(&mut out, &mut first, "is_project", "true".into());
    }
    if !args.phases.is_empty() {
        let phases = args
            .phases
            .iter()
            .map(|phase| {
                let mut out = String::from("{");
                let mut first = true;
                if !phase.name.is_empty() {
                    field(&mut out, &mut first, "name", quote(&phase.name, true));
                }
                if !phase.todos.is_empty() {
                    field(&mut out, &mut first, "todos", marshal_todos(&phase.todos));
                }
                out.push('}');
                out
            })
            .collect::<Vec<_>>()
            .join(",");
        field(&mut out, &mut first, "phases", format!("[{phases}]"));
    }
    out.push('}');
    out
}

/// The TodoItem slice in the same struct-tag shape: status as the enum
/// number, timestamps as plain int64.
fn marshal_todos(todos: &[agent::TodoItem]) -> String {
    let items = todos
        .iter()
        .map(|todo| {
            let mut out = String::from("{");
            let mut first = true;
            let field = |out: &mut String, first: &mut bool, key: &str, value: String| {
                if !*first {
                    out.push(',');
                }
                *first = false;
                out.push_str(&quote(key, true));
                out.push(':');
                out.push_str(&value);
            };
            if !todo.id.is_empty() {
                field(&mut out, &mut first, "id", quote(&todo.id, true));
            }
            if !todo.content.is_empty() {
                field(&mut out, &mut first, "content", quote(&todo.content, true));
            }
            if todo.status != 0 {
                field(&mut out, &mut first, "status", todo.status.to_string());
            }
            if todo.created_at != 0 {
                field(
                    &mut out,
                    &mut first,
                    "created_at",
                    todo.created_at.to_string(),
                );
            }
            if todo.updated_at != 0 {
                field(
                    &mut out,
                    &mut first,
                    "updated_at",
                    todo.updated_at.to_string(),
                );
            }
            if !todo.dependencies.is_empty() {
                let deps = todo
                    .dependencies
                    .iter()
                    .map(|dep| quote(dep, true))
                    .collect::<Vec<_>>()
                    .join(",");
                field(&mut out, &mut first, "dependencies", format!("[{deps}]"));
            }
            out.push('}');
            out
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("[{items}]")
}
