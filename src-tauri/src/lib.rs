//! Tauri shell around `harness-core`.
//!
//! Each `#[tauri::command]` is a thin adapter: it calls the harness and turns
//! errors into strings. Streaming replies reach the window as `chat-event`
//! events carrying a [`ChatEvent`].

mod migrate;

use std::sync::Arc;

use harness_core::harness::ChatEvent;
use harness_core::log::LogEntry;
use harness_core::provider::ProviderInfo;
use harness_core::{Harness, ProviderRegistry, Settings, Skill, SkillInfo, Thread, ThreadSummary};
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

#[tauri::command]
async fn get_settings(harness: HarnessState<'_>) -> CmdResult<Settings> {
    Ok(harness.settings().await)
}

#[tauri::command]
async fn update_settings(harness: HarnessState<'_>, settings: Settings) -> CmdResult<Settings> {
    harness.update_settings(settings).await.map_err(err)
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
            let harness = Harness::open(data_dir, ProviderRegistry::with_defaults())?;
            app.manage(Arc::new(harness));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_providers,
            get_settings,
            update_settings,
            list_threads,
            get_thread,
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
            stop_generation,
            is_generating,
            inspect_request,
        ])
        .run(tauri::generate_context!())
        .expect("error while running the Learning Harness");
}
