//! Tauri shell around `harness-core`.
//!
//! Each `#[tauri::command]` is a thin adapter: it calls the harness and turns
//! errors into strings. Streaming replies reach the window as `chat-event`
//! events carrying a [`ChatEvent`].

mod migrate;

use std::sync::Arc;

use harness_core::goal::GoalAction;
use harness_core::harness::ChatEvent;
use harness_core::log::LogEntry;
use harness_core::mcp::catalog::Integration;
use harness_core::mcp::{McpServerConfig, McpServerStatus};
use harness_core::provider::ProviderInfo;
use harness_core::search::SearchHit;
use harness_core::settings::ProviderSettings;
use harness_core::{
    ApprovalDecision, ApprovalRequest, Harness, ProviderRegistry, Settings, Skill, SkillInfo,
    Thread, ThreadSummary,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

type HarnessState<'a> = State<'a, Arc<Harness>>;
type CmdResult<T> = Result<T, String>;

const CHAT_EVENT: &str = "chat-event";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Serialize)]
struct ProviderStatus {
    #[serde(flatten)]
    info: ProviderInfo,
    /// `None` when ready; otherwise what is missing.
    problem: Option<String>,
}

#[tauri::command]
async fn list_providers(harness: HarnessState<'_>) -> CmdResult<Vec<ProviderStatus>> {
    let mut out = Vec::new();
    for info in harness.providers() {
        let problem = harness.provider_status(&info.id).await.map_err(err)?;
        out.push(ProviderStatus { info, problem });
    }
    Ok(out)
}

/// Calls the provider to check a key, possibly one not saved yet. `None`
/// when it works, else why not.
#[tauri::command]
async fn check_provider_key(
    harness: HarnessState<'_>,
    provider_id: String,
    settings: Option<ProviderSettings>,
) -> CmdResult<Option<String>> {
    harness
        .verify_provider_key(&provider_id, settings)
        .await
        .map_err(err)
}

#[tauri::command]
async fn get_settings(harness: HarnessState<'_>) -> CmdResult<Settings> {
    Ok(harness.settings().await)
}

#[tauri::command]
async fn update_settings(harness: HarnessState<'_>, settings: Settings) -> CmdResult<Settings> {
    harness.update_settings(settings).await.map_err(err)
}

#[tauri::command]
async fn mcp_status(harness: HarnessState<'_>, connect: bool) -> CmdResult<Vec<McpServerStatus>> {
    Ok(harness.mcp_status(connect).await)
}

#[tauri::command]
async fn reconnect_mcp(harness: HarnessState<'_>, name: String) -> CmdResult<Vec<McpServerStatus>> {
    Ok(harness.reconnect_mcp(&name).await)
}

#[tauri::command]
async fn test_mcp_server(
    harness: HarnessState<'_>,
    config: McpServerConfig,
) -> CmdResult<McpServerStatus> {
    Ok(harness.test_mcp_server(config).await)
}

#[tauri::command]
fn list_integrations(harness: HarnessState<'_>) -> Vec<Integration> {
    harness.integrations()
}

#[tauri::command]
fn integration_config(
    harness: HarnessState<'_>,
    id: String,
    values: std::collections::HashMap<String, String>,
) -> CmdResult<McpServerConfig> {
    harness.integration_config(&id, &values).map_err(err)
}

#[tauri::command]
fn pending_approvals(harness: HarnessState<'_>) -> Vec<ApprovalRequest> {
    harness.pending_approvals()
}

#[tauri::command]
async fn resolve_approval(
    harness: HarnessState<'_>,
    call_id: String,
    decision: ApprovalDecision,
) -> CmdResult<()> {
    harness
        .resolve_approval(&call_id, decision)
        .await
        .map_err(err)
}

#[tauri::command]
fn list_threads(harness: HarnessState<'_>) -> CmdResult<Vec<ThreadSummary>> {
    harness.list_threads().map_err(err)
}

#[tauri::command]
fn get_thread(harness: HarnessState<'_>, id: String) -> CmdResult<Thread> {
    harness.get_thread(&id).map_err(err)
}

#[tauri::command]
fn search_threads(
    harness: HarnessState<'_>,
    query: String,
    limit: Option<usize>,
) -> CmdResult<Vec<SearchHit>> {
    harness
        .search_threads(&query, limit.unwrap_or(50))
        .map_err(err)
}

#[tauri::command]
fn get_log(harness: HarnessState<'_>, primary_id: String) -> CmdResult<Vec<LogEntry>> {
    harness.get_log(&primary_id).map_err(err)
}

#[tauri::command]
fn list_skills(harness: HarnessState<'_>) -> CmdResult<Vec<SkillInfo>> {
    harness.list_skills().map_err(err)
}

#[tauri::command]
fn get_skill(harness: HarnessState<'_>, name: String) -> CmdResult<Skill> {
    harness.get_skill(&name).map_err(err)
}

#[tauri::command]
fn save_skill(
    harness: HarnessState<'_>,
    name: String,
    description: String,
    instructions: String,
) -> CmdResult<Skill> {
    harness
        .save_skill(&name, &description, &instructions)
        .map_err(err)
}

#[tauri::command]
fn delete_skill(harness: HarnessState<'_>, name: String) -> CmdResult<()> {
    harness.delete_skill(&name).map_err(err)
}

#[tauri::command]
fn skills_dir(harness: HarnessState<'_>) -> String {
    harness.skills_dir().display().to_string()
}

#[tauri::command]
async fn create_thread(harness: HarnessState<'_>) -> CmdResult<Thread> {
    harness.create_thread().await.map_err(err)
}

#[tauri::command]
async fn delete_thread(harness: HarnessState<'_>, id: String) -> CmdResult<()> {
    harness.delete_thread(&id).await.map_err(err)
}

#[tauri::command]
async fn rename_thread(harness: HarnessState<'_>, id: String, title: String) -> CmdResult<Thread> {
    harness.rename_thread(&id, &title).await.map_err(err)
}

#[tauri::command]
async fn set_thread_model(
    harness: HarnessState<'_>,
    id: String,
    provider: String,
    model: String,
) -> CmdResult<Thread> {
    harness
        .set_thread_model(&id, &provider, &model)
        .await
        .map_err(err)
}

#[tauri::command]
async fn set_system_prompt(
    harness: HarnessState<'_>,
    id: String,
    prompt: Option<String>,
) -> CmdResult<Thread> {
    harness.set_system_prompt(&id, prompt).await.map_err(err)
}

#[tauri::command]
async fn send_message(
    app: AppHandle,
    harness: HarnessState<'_>,
    thread_id: String,
    text: String,
) -> CmdResult<Thread> {
    let emit = Arc::new(move |event: ChatEvent| {
        let _ = app.emit(CHAT_EVENT, event);
    });
    harness
        .inner()
        .send_message(&thread_id, &text, emit)
        .await
        .map_err(err)
}

/// Pause, resume or clear a thread's goal.
#[tauri::command]
async fn goal_action(
    app: AppHandle,
    harness: HarnessState<'_>,
    thread_id: String,
    action: GoalAction,
) -> CmdResult<Thread> {
    let emit = Arc::new(move |event: ChatEvent| {
        let _ = app.emit(CHAT_EVENT, event);
    });
    harness
        .inner()
        .goal_action(&thread_id, action, emit)
        .await
        .map_err(err)
}

/// The HTTP request behind an assistant message, rebuilt for the inspector.
#[tauri::command]
async fn inspect_request(
    harness: HarnessState<'_>,
    thread_id: String,
    message_id: String,
) -> CmdResult<serde_json::Value> {
    harness
        .inspect_request(&thread_id, &message_id)
        .await
        .map_err(err)
}

#[tauri::command]
fn stop_generation(harness: HarnessState<'_>, thread_id: String) -> bool {
    harness.stop(&thread_id)
}

#[tauri::command]
fn is_generating(harness: HarnessState<'_>, thread_id: String) -> bool {
    harness.is_running(&thread_id)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            migrate::move_old_data_dir(&data_dir);
            let harness = Arc::new(Harness::open(data_dir, ProviderRegistry::with_defaults())?);
            // Start MCP servers now, so the first message doesn't wait for them.
            let warm = harness.clone();
            tauri::async_runtime::spawn(async move {
                // First run: start with the integrations that need no setup.
                let _ = warm.seed_default_integrations().await;
                warm.mcp_status(true).await;
            });
            app.manage(harness);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_providers,
            check_provider_key,
            get_settings,
            update_settings,
            mcp_status,
            reconnect_mcp,
            test_mcp_server,
            pending_approvals,
            list_integrations,
            integration_config,
            resolve_approval,
            list_threads,
            get_thread,
            search_threads,
            get_log,
            list_skills,
            get_skill,
            save_skill,
            delete_skill,
            skills_dir,
            create_thread,
            delete_thread,
            rename_thread,
            set_thread_model,
            set_system_prompt,
            send_message,
            goal_action,
            stop_generation,
            is_generating,
            inspect_request,
        ])
        .run(tauri::generate_context!())
        .expect("error while running the Learning Harness");
}
