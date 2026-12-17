import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api } from "./api";
import type {
  ApprovalDecision,
  ApprovalRequest,
  ChatEvent,
  LogEntry,
  ProviderStatus,
  Settings,
  SkillInfo,
  Thread,
  ThreadSummary,
} from "./types";
import { Sidebar } from "./components/Sidebar";
import { ChatView, type LiveReply } from "./components/ChatView";
import { SettingsDialog } from "./components/SettingsDialog";

export default function App() {
  const [threads, setThreads] = useState<ThreadSummary[]>([]);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [active, setActive] = useState<Thread | null>(null);
  const [live, setLive] = useState<Record<string, LiveReply>>({});
  const [providers, setProviders] = useState<ProviderStatus[]>([]);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [showSettings, setShowSettings] = useState(false);
  const [skills, setSkills] = useState<SkillInfo[]>([]);
  const [error, setError] = useState<string | null>(null);
  /** The shared log of the active thread's family. */
  const [log, setLog] = useState<LogEntry[]>([]);
  /** Tool calls waiting for the user to allow them, in every thread. */
  const [approvals, setApprovals] = useState<ApprovalRequest[]>([]);

  const activeIdRef = useRef(activeId);
  activeIdRef.current = activeId;

  const report = useCallback((e: unknown) => setError(String(e)), []);
  const refreshThreads = useCallback(() => api.listThreads().then(setThreads).catch(report), [report]);
  const refreshSkills = useCallback(() => api.listSkills().then(setSkills).catch(report), [report]);
  const refreshProviders = useCallback(() => api.listProviders().then(setProviders).catch(report), [report]);

  // Initial load.
  useEffect(() => {
    refreshProviders();
    refreshSkills();
    api.getSettings().then(setSettings).catch(report);
    api.pendingApprovals().then(setApprovals).catch(report);
    api
      .listThreads()
      .then((list) => {
        setThreads(list);
        if (list.length > 0) setActiveId(list[0].id);
      })
      .catch(report);
  }, [refreshProviders, refreshSkills, report]);

  // Load the selected thread.
  useEffect(() => {
    if (!activeId) {
      setActive(null);
      return;
    }
    api.getThread(activeId).then(setActive).catch(report);
  }, [activeId, report]);

  // The family log of the active thread (a primary and its sub-threads).
  const familyId = active ? (active.parent_id ?? active.id) : null;
  const familyRef = useRef(familyId);
  familyRef.current = familyId;
  useEffect(() => {
    setLog([]);
    if (familyId) api.getLog(familyId).then(setLog).catch(report);
  }, [familyId, report]);

  // Streaming events from the core.
  useEffect(() => {
    return api.onChatEvent((e: ChatEvent) => {
      if (e.type === "log_appended") {
        if (e.primary_id === familyRef.current)
          setLog((l) => (l.some((x) => x.seq === e.entry.seq) ? l : [...l, e.entry]));
        if (e.entry.kind === "status" || e.entry.kind === "spawned") refreshThreads();
        return;
      }
      if (e.type === "approval_requested") {
        setApprovals((a) => (a.some((x) => x.call_id === e.request.call_id) ? a : [...a, e.request]));
        return;
      }
      if (e.type === "approval_resolved") {
        setApprovals((a) => a.filter((x) => x.call_id !== e.call_id));
        // "Always allow" changed the server's settings.
        if (e.decision === "always_allow") api.getSettings().then(setSettings).catch(report);
        return;
      }
      if (e.type === "tool_started") {
        setLive((l) => (l[e.thread_id] ? { ...l, [e.thread_id]: { ...l[e.thread_id], runningTool: e.name } } : l));
        return;
      }
      if (e.type === "message_added") {
        // A model saved a skill: show it in the slash menu right away.
        if (e.message.parts.some((p) => p.type === "tool_result" && p.name === "save_skill")) refreshSkills();
        if (e.thread_id === activeIdRef.current) {
          setActive((t) =>
            t && t.id === e.thread_id && !t.messages.some((m) => m.id === e.message.id)
              ? { ...t, messages: [...t.messages, e.message] }
              : t,
          );
        }
        // A reply that called tools is now saved; the next model call streams
        // into a fresh live reply.
        setLive((l) =>
          l[e.thread_id] && e.message.id === l[e.thread_id].messageId
            ? { ...l, [e.thread_id]: { ...l[e.thread_id], text: "", thinking: "", notices: [], runningTool: undefined } }
            : l,
        );
        refreshThreads();
        return;
      }
      if (e.type === "finished") {
        setLive((l) => {
          const { [e.thread_id]: _, ...rest } = l;
          return rest;
        });
        if (e.thread_id === activeIdRef.current) {
          setActive((t) =>
            t && t.id === e.thread_id && !t.messages.some((m) => m.id === e.message.id)
              ? { ...t, messages: [...t.messages, e.message] }
              : t,
          );
        }
        refreshThreads();
        return;
      }
      setLive((l) => {
        const cur: LiveReply =
          e.type === "started"
            ? { messageId: e.message_id, model: e.model, text: "", thinking: "", notices: [] }
            : (l[e.thread_id] ?? { messageId: e.message_id, model: "", text: "", thinking: "", notices: [] });
        const next = { ...cur };
        if (e.type === "text_delta") next.text += e.text;
        if (e.type === "thinking_delta") next.thinking += e.text;
        if (e.type === "notice") next.notices = [...cur.notices, e.message];
        return { ...l, [e.thread_id]: next };
      });
    });
  }, [refreshThreads, refreshSkills, report]);

  const resolveApproval = (callId: string, decision: ApprovalDecision) =>
    api.resolveApproval(callId, decision).catch((e) => {
      // Already answered or the turn ended: drop the stale card.
      setApprovals((a) => a.filter((x) => x.call_id !== callId));
      report(e);
    });

  const updateActive = (t: Thread) => {
    setActive(t);
    refreshThreads();
  };

  const newThread = async () => {
    try {
      const t = await api.createThread();
      setActive(t);
      setActiveId(t.id);
      refreshThreads();
    } catch (e) {
      report(e);
    }
  };

  const deleteThread = async (id: string) => {
    try {
      await api.deleteThread(id);
      const list = await api.listThreads();
      setThreads(list);
      if (id === activeId) setActiveId(list[0]?.id ?? null);
    } catch (e) {
      report(e);
    }
  };

  const renameThread = async (id: string, title: string) => {
    try {
      const t = await api.renameThread(id, title);
      if (id === activeId) setActive(t);
      refreshThreads();
    } catch (e) {
      report(e);
    }
  };

  const send = async (text: string) => {
    let thread = active;
    try {
      if (!thread) {
        thread = await api.createThread();
        setActiveId(thread.id);
      }
      updateActive(await api.sendMessage(thread.id, text));
      return true;
    } catch (e) {
      report(e);
      return false;
    }
  };

  const provider = useMemo(
    () => providers.find((p) => p.id === active?.provider) ?? providers[0],
    [providers, active?.provider],
  );

  return (
    <div className="app">
      <Sidebar
        threads={threads}
        activeId={activeId}
        busy={new Set(Object.keys(live))}
        waiting={new Set(approvals.map((a) => a.thread_id))}
        onSelect={setActiveId}
        onNew={newThread}
        onDelete={deleteThread}
        onRename={renameThread}
        onSettings={() => setShowSettings(true)}
        isMock={api.isMock}
      />
      <main className="main">
        {error && (
          <div className="banner error" role="alert">
            <span>{error}</span>
            <button className="link" onClick={() => setError(null)}>
              Dismiss
            </button>
          </div>
        )}
        {provider?.problem && (
          <div className="banner warn">
            <span>
              {provider.display_name}: {provider.problem}.
            </span>
            <button className="link" onClick={() => setShowSettings(true)}>
              Open settings
            </button>
          </div>
        )}
        <ChatView
          thread={active}
          threads={threads}
          log={log}
          onOpenThread={setActiveId}
          providers={providers}
          settings={settings}
          skills={skills}
          live={active ? live[active.id] : undefined}
          approvals={approvals.filter((a) => a.thread_id === active?.id)}
          onResolveApproval={resolveApproval}
          onSend={send}
          onStop={() => active && api.stopGeneration(active.id).catch(report)}
          onModelChange={(p, m) => active && api.setThreadModel(active.id, p, m).then(updateActive).catch(report)}
          onSystemPrompt={(s) => active && api.setSystemPrompt(active.id, s).then(updateActive).catch(report)}
        />
      </main>
      {showSettings && settings && (
        <SettingsDialog
          settings={settings}
          providers={providers}
          skills={skills}
          onSkillsChanged={refreshSkills}
          onError={report}
          onClose={() => setShowSettings(false)}
          onSave={async (s) => {
            try {
              setSettings(await api.updateSettings(s));
              await refreshProviders();
              setShowSettings(false);
            } catch (e) {
              report(e);
            }
          }}
        />
      )}
    </div>
  );
}
