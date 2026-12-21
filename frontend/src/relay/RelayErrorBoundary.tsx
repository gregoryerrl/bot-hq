import { Component, type ErrorInfo, type ReactNode } from "react";
import { setUiShell } from "./shellSetting";

interface State {
  error: Error | null;
  writing: boolean;
  writeError: string | null;
}

/**
 * Rollback layer 2(b): whatever breaks inside Relay — a render, a data shape
 * it did not expect — the owner still has a way back. The fallback is plain
 * markup: no Relay styles, no queries, no router; one button writes
 * `ui_shell = classic` and reloads the window at the classic home.
 */
export class RelayErrorBoundary extends Component<{ children: ReactNode }, State> {
  state: State = { error: null, writing: false, writeError: null };

  static getDerivedStateFromError(error: Error): Partial<State> {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("Relay failed to render", error, info.componentStack);
  }

  private back = async () => {
    this.setState({ writing: true, writeError: null });
    try {
      await setUiShell("classic");
      window.location.assign("/");
    } catch (e) {
      const message = e && typeof e === "object" && "message" in e ? String((e as { message: unknown }).message) : String(e);
      this.setState({ writing: false, writeError: message });
    }
  };

  render() {
    const { error, writing, writeError } = this.state;
    if (!error) return this.props.children;
    return (
      <div role="alert" style={{ padding: 24, maxWidth: 720 }}>
        <h1>Relay could not draw this screen</h1>
        <p>{error.message || String(error)}</p>
        <p>The classic interface is unaffected. This button switches back to it.</p>
        <button type="button" onClick={this.back} disabled={writing}>
          {writing ? "Switching…" : "Back to the classic UI"}
        </button>
        {writeError && (
          <p>
            The setting could not be written ({writeError}). A controller can switch back with{" "}
            <code>app_control admin set_setting ui_shell classic</code>.
          </p>
        )}
      </div>
    );
  }
}
