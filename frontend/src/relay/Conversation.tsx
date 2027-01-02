import { useState, type ReactNode } from "react";
import { ChatPane } from "../components/ChatPane";
import { FileViewerDialog } from "../components/FileViewerDialog";
import { everythingPlace, setChatMode, useChatModes, type ChatMode } from "./chatPlaces";
import { MessageBox } from "./MessageBox";
import { RadioChat, sendingDoes } from "./RadioChat";
import type { Station } from "./stations";

const MODES: [ChatMode, string, string][] = [
  ["lines", "Lines", "What you and this Driver said."],
  ["everything", "Everything", "The session's transcript with its tools."],
];

/**
 * The one conversation with a project's Driver: its transcript, as what was
 * said (`Lines`) or as the whole session with its tools (`Everything`), over the
 * one box that writes to it. The box is the same through a change of transcript
 * and while another surface of a narrow window covers it (`shown`), so what is
 * typed or under way in it stays. `stopped`: why it takes no message any more.
 */
export function Conversation({ station, shown, stopped = null, notice }: {
  station: Station;
  shown: boolean;
  stopped?: string | null;
  /** What has changed about this Driver, over its transcript. */
  notice?: ReactNode;
}) {
  const sessionId = station.sessionId;
  const mode = useChatModes((s) => s.of[sessionId] ?? "lines");
  const [viewFile, setViewFile] = useState<{ sessionId: string; path: string } | null>(null);
  const onWhole = () => setChatMode(sessionId, "everything");
  return (
    <>
      <div className="rl-chatmodes">
        <div className="rl-span" role="group" aria-label="Transcript">
          {MODES.map(([of, label]) => (
            <button key={of} type="button" aria-pressed={of === mode} onClick={() => setChatMode(sessionId, of)}>
              {label}
            </button>
          ))}
        </div>
        <small>{MODES.find(([of]) => of === mode)![2]}</small>
      </div>
      {notice}
      {mode === "lines" ? (
        <RadioChat station={station} shown={shown} onWhole={onWhole} />
      ) : (
        <div className="rl-everything rl-hosted rl-skin" role="region" aria-label="The whole transcript">
          <ChatPane
            sessionId={sessionId}
            onViewFile={(path) => setViewFile({ sessionId, path })}
            foldNotices
            pendingToolLabel="Awaiting tool result"
            place={everythingPlace(sessionId)}
          />
        </div>
      )}
      <MessageBox
        sessionId={sessionId}
        whose="This Driver"
        label="Message this Driver"
        sendLabel="Send to Driver"
        placeholder={station.project ? `Message ${station.project}'s Driver…` : "Message this Driver…"}
        effect={sendingDoes(station)}
        stopped={stopped}
        more={
          mode === "lines" && (
            <button type="button" className="rl-inplace" onClick={onWhole}>
              Show everything
            </button>
          )
        }
      />
      <div className="rl-skin rl-over">
        <FileViewerDialog target={viewFile} onClose={() => setViewFile(null)} />
      </div>
    </>
  );
}
