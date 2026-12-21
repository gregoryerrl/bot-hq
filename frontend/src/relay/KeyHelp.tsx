import { useEffect, useRef } from "react";
import { KEY_MAP } from "./keys";

/** The keyboard map (`?`); Esc or its button closes it. */
export function KeyHelp({ onClose }: { onClose: () => void }) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    box.current?.focus();
  }, []);
  return (
    <div className="rl-keyhelp" role="dialog" aria-label="Keyboard map" tabIndex={-1} ref={box}>
      <h2>Keyboard</h2>
      <dl>
        {KEY_MAP.map(([keys, what]) => (
          <div key={keys}>
            <dt>
              <kbd>{keys}</kbd>
            </dt>
            <dd>{what}</dd>
          </div>
        ))}
      </dl>
      <p>Keys do nothing while you type in a field, and on a classic page hosted here only Ctrl+Shift+K works.</p>
      <button type="button" className="rl-soft" onClick={onClose}>
        Close
      </button>
    </div>
  );
}
