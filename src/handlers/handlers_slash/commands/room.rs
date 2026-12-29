//! `/room` slash command for multi-agent group chat rooms (ADR-0050).

use super::super::record::{record_ack, record_command, record_error};
use crate::handlers::handlers_slash::SlashEnv;
use crate::hosting::thread_driver::send_harness_state_for_session;
use nuo_protocol::room::{MAX_ROOM_MEMBERS, MAX_TURNS_PER_ROUND, MIN_ROOM_MEMBERS};
use nuo_protocol::{AgentSelection, CommandResult, FloorMode, LoopStatus, RoomConfig, RoomMember};

pub(crate) async fn room(env: SlashEnv<'_>, name: &str, args: &str, _parts: &[&str]) {
    let tokens = match tokenize_args(args) {
        Ok(tokens) => tokens,
        Err(error) => {
            record_error(env.session, env.resp_tx, name, args, error).await;
            return;
        }
    };
    let sub = tokens
        .first()
        .map(String::as_str)
        .unwrap_or("status")
        .to_ascii_lowercase();
    let rest = if tokens.is_empty() {
        &[][..]
    } else {
        &tokens[1..]
    };

    match sub.as_str() {
        "status" => room_status(env, name, args).await,
        "create" => room_create(env, name, args, rest).await,
        "add" => room_add(env, name, args, rest).await,
        "remove" | "rm" => room_remove(env, name, args, rest).await,
        "mode" => room_mode(env, name, args, rest).await,
        "max-turns" | "max_turns" | "turns" => room_max_turns(env, name, args, rest).await,
        "name" | "rename" => room_name(env, name, args, rest).await,
        "close" | "leave" => room_close(env, name, args).await,
        _ => {
            record_error(
                env.session,
                env.resp_tx,
                name,
                args,
                format!(
                    "Unknown `/room` subcommand `{sub}`.\n\
                     Usage: `/room [status|create|add|remove|mode|max-turns|name|close]`"
                ),
            )
            .await;
        }
    }
}

async fn room_status(env: SlashEnv<'_>, name: &str, args: &str) {
    let text = match env.session.room_config() {
        Some(room) => format_room_summary(&room),
        None => [
            "This thread is currently in single-agent mode (not a room).",
            "",
            "Start a room with:",
            "  `/room create <agent1> <agent2> [...agentN] [--name <title>] [--mode round-robin|mention-only]`",
            "",
            "Use `/agent` to list available built-in and installed agents.",
        ]
        .join("\n"),
    };
    record_command(
        env.session,
        env.resp_tx,
        name,
        args,
        CommandResult::Text(text),
    )
    .await;
}

async fn room_create(env: SlashEnv<'_>, name: &str, args: &str, rest: &[String]) {
    let parsed = match parse_room_create(rest) {
        Ok(parsed) => parsed,
        Err(error) => {
            record_error(env.session, env.resp_tx, name, args, error).await;
            return;
        }
    };

    let has_workspace = env.session.workspace_root().is_some();
    let mut members = Vec::with_capacity(parsed.agent_ids.len());
    for raw_id in &parsed.agent_ids {
        match resolve_room_member(raw_id, has_workspace) {
            Ok(member) => members.push(member),
            Err(error) => {
                record_error(env.session, env.resp_tx, name, args, error).await;
                return;
            }
        }
    }

    let mut config = match RoomConfig::new(members) {
        Ok(cfg) => cfg,
        Err(error) => {
            record_error(env.session, env.resp_tx, name, args, error).await;
            return;
        }
    };
    config.name = parsed.name;
    if let Some(mode) = parsed.mode {
        config.mode = mode;
    }
    if let Some(max_turns) = parsed.max_turns {
        config.max_turns_per_round = max_turns;
    }
    if let Err(error) = config.validate() {
        record_error(env.session, env.resp_tx, name, args, error).await;
        return;
    }

    if let Err(error) = env.session.set_room_config(Some(config.clone())).await {
        record_error(env.session, env.resp_tx, name, args, error).await;
        return;
    }
    env.agent.set_room_config(Some(config.clone()));

    // Ensure the active role on the thread belongs to the room roster.
    let current_role = env.agent.active_role().or_else(|| env.session.role());
    if !current_role
        .as_deref()
        .is_some_and(|id| config.members.iter().any(|m| m.id == id))
        && let Some(lead) = config.members.first()
        && let Some(activation) = crate::composition::role_plugins::activate_role(
            env.agent,
            &lead.id,
            env.session.persistence(),
            env.session.workspace_root(),
        )
    {
        let _ = env.session.set_role(activation.manifest).await;
    }

    let thread_id = env.session.id().await;
    send_harness_state_for_session(
        env.resp_tx,
        &thread_id,
        env.agent,
        env.session,
        LoopStatus::Idle,
    )
    .await;

    record_ack(
        env.session,
        env.resp_tx,
        name,
        args,
        format!(
            "Room ready: {} ({}, max {} turns/round)",
            config.header_label(),
            config.mode.as_str(),
            config.max_turns_per_round
        ),
    )
    .await;
}

async fn room_add(env: SlashEnv<'_>, name: &str, args: &str, rest: &[String]) {
    let Some(raw_id) = rest.first().map(String::as_str).filter(|s| !s.is_empty()) else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            "Usage: `/room add <agent>`",
        )
        .await;
        return;
    };
    let Some(mut config) = env.session.room_config() else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            "This thread is not a room yet. Start one with `/room create <agent1> <agent2>`.",
        )
        .await;
        return;
    };
    let member = match resolve_room_member(raw_id, env.session.workspace_root().is_some()) {
        Ok(member) => member,
        Err(error) => {
            record_error(env.session, env.resp_tx, name, args, error).await;
            return;
        }
    };
    if config.members.iter().any(|m| m.id == member.id) {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            format!("Agent `{}` is already in this room.", member.id),
        )
        .await;
        return;
    }
    if config.members.len() >= MAX_ROOM_MEMBERS {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            format!("Room already has the maximum {MAX_ROOM_MEMBERS} members."),
        )
        .await;
        return;
    }
    let added_label = member.display_label().to_string();
    let added_id = member.id.clone();
    config.members.push(member);
    persist_room_mutation(
        env,
        name,
        args,
        config,
        format!("Added `{added_label}` (`@{added_id}`) to room."),
    )
    .await;
}

async fn room_remove(env: SlashEnv<'_>, name: &str, args: &str, rest: &[String]) {
    let Some(raw_id) = rest.first().map(String::as_str).filter(|s| !s.is_empty()) else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            "Usage: `/room remove <agent>`",
        )
        .await;
        return;
    };
    let Some(mut config) = env.session.room_config() else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            "This thread is not a room.",
        )
        .await;
        return;
    };
    let target = raw_id.trim_start_matches('@');
    let Some(pos) = config.members.iter().position(|m| {
        m.id.eq_ignore_ascii_case(target) || m.display_label().eq_ignore_ascii_case(target)
    }) else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            format!("Agent `{raw_id}` is not in this room."),
        )
        .await;
        return;
    };
    if config.members.len() <= MIN_ROOM_MEMBERS {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            format!(
                "A room needs at least {MIN_ROOM_MEMBERS} agents. Use `/room close` to return to single-agent mode."
            ),
        )
        .await;
        return;
    }
    let removed = config.members.remove(pos);
    persist_room_mutation(
        env,
        name,
        args,
        config,
        format!(
            "Removed `{}` (`@{}`) from room.",
            removed.display_label(),
            removed.id
        ),
    )
    .await;
}

async fn room_mode(env: SlashEnv<'_>, name: &str, args: &str, rest: &[String]) {
    let Some(raw_mode) = rest.first().map(String::as_str) else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            "Usage: `/room mode <round-robin|mention-only>`",
        )
        .await;
        return;
    };
    let Some(mode) = FloorMode::parse(raw_mode) else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            format!("Unknown floor mode `{raw_mode}`. Use `round-robin` or `mention-only`."),
        )
        .await;
        return;
    };
    let Some(mut config) = env.session.room_config() else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            "This thread is not a room.",
        )
        .await;
        return;
    };
    config.mode = mode;
    persist_room_mutation(
        env,
        name,
        args,
        config,
        format!("Room floor mode set to `{}`.", mode.as_str()),
    )
    .await;
}

async fn room_max_turns(env: SlashEnv<'_>, name: &str, args: &str, rest: &[String]) {
    let Some(raw_turns) = rest.first().map(String::as_str) else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            format!("Usage: `/room max-turns <1..={MAX_TURNS_PER_ROUND}>`"),
        )
        .await;
        return;
    };
    let Ok(turns) = raw_turns.parse::<u8>() else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            format!("Invalid turn cap `{raw_turns}`. Enter an integer between 1 and {MAX_TURNS_PER_ROUND}."),
        )
        .await;
        return;
    };
    let Some(mut config) = env.session.room_config() else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            "This thread is not a room.",
        )
        .await;
        return;
    };
    config.max_turns_per_round = turns;
    persist_room_mutation(
        env,
        name,
        args,
        config,
        format!("Room max speaker turns per round set to {turns}."),
    )
    .await;
}

async fn room_name(env: SlashEnv<'_>, name: &str, args: &str, rest: &[String]) {
    let Some(mut config) = env.session.room_config() else {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            "This thread is not a room.",
        )
        .await;
        return;
    };
    if rest.is_empty() || rest.first().map(String::as_str) == Some("--clear") {
        config.name = None;
        persist_room_mutation(env, name, args, config, "Cleared room title.".to_string()).await;
        return;
    }
    let title = rest.join(" ");
    config.name = Some(title.clone());
    persist_room_mutation(
        env,
        name,
        args,
        config,
        format!("Room title set to `{title}`."),
    )
    .await;
}

async fn room_close(env: SlashEnv<'_>, name: &str, args: &str) {
    if env.session.room_config().is_none() {
        record_error(
            env.session,
            env.resp_tx,
            name,
            args,
            "This thread is not in room mode.",
        )
        .await;
        return;
    }
    if let Err(error) = env.session.set_room_config(None).await {
        record_error(env.session, env.resp_tx, name, args, error).await;
        return;
    }
    env.agent.set_room_config(None);
    let thread_id = env.session.id().await;
    send_harness_state_for_session(
        env.resp_tx,
        &thread_id,
        env.agent,
        env.session,
        LoopStatus::Idle,
    )
    .await;
    record_ack(
        env.session,
        env.resp_tx,
        name,
        args,
        "Closed room mode; thread returned to single-agent mode.",
    )
    .await;
}

async fn persist_room_mutation(
    env: SlashEnv<'_>,
    name: &str,
    args: &str,
    config: RoomConfig,
    ack: String,
) {
    if let Err(error) = config.validate() {
        record_error(env.session, env.resp_tx, name, args, error).await;
        return;
    }
    if let Err(error) = env.session.set_room_config(Some(config.clone())).await {
        record_error(env.session, env.resp_tx, name, args, error).await;
        return;
    }
    env.agent.set_room_config(Some(config));
    let thread_id = env.session.id().await;
    send_harness_state_for_session(
        env.resp_tx,
        &thread_id,
        env.agent,
        env.session,
        LoopStatus::Idle,
    )
    .await;
    record_ack(env.session, env.resp_tx, name, args, ack).await;
}

fn format_room_summary(room: &RoomConfig) -> String {
    let mut lines = Vec::new();
    lines.push(format!("Room: {}", room.header_label()));
    lines.push(format!("Floor mode: `{}`", room.mode.as_str()));
    lines.push(format!("Max turns/round: {}", room.max_turns_per_round));
    lines.push("Members:".to_string());
    for (idx, member) in room.members.iter().enumerate() {
        let lead = if idx == 0 { " [lead]" } else { "" };
        lines.push(format!(
            "  • {} (`@{}`){lead}",
            member.display_label(),
            member.id
        ));
    }
    lines.push(String::new());
    lines.push(
        "Tip: `@<agent>` addresses specific speakers, `@all` addresses everyone, and `/room close` exits room mode."
            .to_string(),
    );
    lines.join("\n")
}

/// Resolve a room member from built-in agents (`developer`) or installed Agent plugins.
fn resolve_room_member(raw_id: &str, has_workspace: bool) -> Result<RoomMember, String> {
    let trimmed = raw_id.trim().trim_start_matches('@');
    let canonical = nuo_plugin_host::roles::canonical_role_id(trimmed)?;
    if let Some(plugin) = nuo_plugin_host::roles::AgentDefinitionRegistry::load_one(&canonical) {
        if plugin.manifest.workspace_bound() && !has_workspace {
            return Err(format!(
                "Agent `{canonical}` requires a bound workspace and cannot join a workspace-free room."
            ));
        }
        return Ok(RoomMember::new(canonical, plugin.manifest.name));
    }
    if let Some(selection) = AgentSelection::parse(&canonical) {
        let profile = nuo_protocol::AgentDefinition::from_selection(
            selection,
            &nuo_protocol::AgentIdentity::default(),
        );
        return Ok(RoomMember::new(selection.as_str(), profile.display_label()));
    }
    Err(format!(
        "Unknown agent `{canonical}`. Use `/agent` to list built-in and installed agents."
    ))
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedRoomCreate {
    agent_ids: Vec<String>,
    name: Option<String>,
    mode: Option<FloorMode>,
    max_turns: Option<u8>,
}

fn parse_room_create(tokens: &[String]) -> Result<ParsedRoomCreate, String> {
    let mut agent_ids = Vec::new();
    let mut name = None;
    let mut mode = None;
    let mut max_turns = None;

    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "--name" | "-n" => {
                i += 1;
                let value = tokens
                    .get(i)
                    .ok_or_else(|| "Missing value after `--name`.".to_string())?;
                name = Some(value.clone());
            }
            "--mode" | "-m" => {
                i += 1;
                let value = tokens
                    .get(i)
                    .ok_or_else(|| "Missing value after `--mode`.".to_string())?;
                mode = Some(FloorMode::parse(value).ok_or_else(|| {
                    format!("Unknown floor mode `{value}`. Use `round-robin` or `mention-only`.")
                })?);
            }
            "--max-turns" | "--turns" => {
                i += 1;
                let value = tokens
                    .get(i)
                    .ok_or_else(|| "Missing value after `--max-turns`.".to_string())?;
                let parsed = value.parse::<u8>().map_err(|_| {
                    format!(
                        "Invalid `--max-turns` value `{value}`. Use an integer between 1 and {MAX_TURNS_PER_ROUND}."
                    )
                })?;
                max_turns = Some(parsed);
            }
            flag if flag.starts_with("--") => {
                return Err(format!("Unknown flag `{flag}` for `/room create`."));
            }
            id => agent_ids.push(id.to_string()),
        }
        i += 1;
    }

    if agent_ids.len() < MIN_ROOM_MEMBERS {
        return Err(format!(
            "Usage: `/room create <agent1> <agent2> [...agentN] [--name <title>] [--mode round-robin|mention-only]` \
             (requires at least {MIN_ROOM_MEMBERS} agents)."
        ));
    }

    Ok(ParsedRoomCreate {
        agent_ids,
        name,
        mode,
        max_turns,
    })
}

/// Minimal quote-aware argument tokenizer supporting single and double quotes.
fn tokenize_args(input: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = in_quote {
            if ch == '\\' && q == '"' {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            } else if ch == q {
                in_quote = None;
            } else {
                current.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            in_quote = Some(ch);
        } else if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if in_quote.is_some() {
        return Err("Unclosed quote in `/room` command arguments.".to_string());
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_and_parse_room_create_supports_quoted_name_mode_and_max_turns() {
        let tokens = tokenize_args(
            r#"create developer auditor --name "Arch Council" --mode mention-only --max-turns 3"#,
        )
        .unwrap();
        assert_eq!(tokens[0], "create");
        let parsed = parse_room_create(&tokens[1..]).unwrap();
        assert_eq!(
            parsed,
            ParsedRoomCreate {
                agent_ids: vec!["developer".into(), "auditor".into()],
                name: Some("Arch Council".into()),
                mode: Some(FloorMode::MentionOnly),
                max_turns: Some(3),
            }
        );
    }

    #[test]
    fn tokenize_rejects_unclosed_quote() {
        assert!(tokenize_args(r#"create developer auditor --name "Arch"#).is_err());
    }

    #[test]
    fn parse_room_create_rejects_too_few_agents_and_unknown_flags() {
        let one = tokenize_args("create developer").unwrap();
        assert!(parse_room_create(&one[1..]).is_err());
        let bad_flag = tokenize_args("create developer auditor --bogus 1").unwrap();
        assert!(parse_room_create(&bad_flag[1..]).is_err());
    }

    #[test]
    fn resolve_room_member_accepts_developer_and_rejects_unknown() {
        let dev = resolve_room_member("@developer", true).unwrap();
        assert_eq!(dev.id, "developer");
        assert_eq!(dev.name, "Developer");
        assert!(resolve_room_member("nonexistent-agent-xyz", true).is_err());
    }
}
