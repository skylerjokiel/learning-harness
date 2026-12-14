import { useRef, useState } from "react";

interface Props {
  busy: boolean;
  onSend: (text: string) => Promise<boolean>;
  onStop: () => void;
}

export function Composer({ busy, onSend, onStop }: Props) {
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const ref = useRef<HTMLTextAreaElement>(null);

  const submit = async () => {
    const t = text.trim();
    if (!t || busy || sending) return;
    setSending(true);
    const ok = await onSend(t);
    setSending(false);
    if (ok) setText("");
    ref.current?.focus();
  };

  return (
    <div className="composer">
      <textarea
        ref={ref}
        autoFocus
        rows={Math.min(8, Math.max(1, text.split("\n").length))}
        placeholder="Message Claude…  (Enter to send, Shift+Enter for a new line)"
        value={text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
            e.preventDefault();
            submit();
          }
        }}
      />
      {busy ? (
        <button className="stop" onClick={onStop}>
          Stop
        </button>
      ) : (
        <button className="primary" onClick={submit} disabled={!text.trim() || sending}>
          Send
        </button>
      )}
    </div>
  );
}
