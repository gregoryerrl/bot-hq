import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { TerminalPane, type TerminalOpening } from "./TerminalPane";
import { Button } from "./ui/Button";
import { errorMessage } from "../hooks/useInvoke";

type Attempt = { id: string; opening: Promise<TerminalOpening> };

async function closeSetup(attempt: Attempt) {
  const terminal = await attempt.opening.catch(() => null);
  if (terminal) await invoke("native_checkout_trust_close", {attempt: attempt.id, terminal: terminal.terminal});
}

type Props = { project: string; busy: boolean } & (
  { task: number; failure: number; retry: () => void } | { task?: never; failure?: never; retry?: never }
);

export function CheckoutTrust({project, task, failure, busy, retry}: Props) {
  const held = useRef<Attempt | null>(null);
  const [show, setShow] = useState<Attempt | null>(null);
  const [closing, setClosing] = useState(false);
  const [error,setError] = useState("");
  useEffect(() => () => {
    const attempt = held.current;
    held.current = null;
    if (attempt) void closeSetup(attempt).catch(() => {});
  }, []);
  useEffect(() => {
    if (!show) return;
    const timer = setInterval(() => {
      void show.opening.then(async ({ terminal }) => {
        if (held.current !== show) return;
        const active = await invoke<boolean>("native_checkout_trust_ping", { project, terminal });
        if (!active && held.current === show) {
          clearInterval(timer);
          setError("The setup terminal has ended. You can close setup.");
        }
      }).catch(() => {});
    }, 5000);
    return () => clearInterval(timer);
  }, [project,show]);
  function open() {
    if (held.current) return;
    const id = crypto.randomUUID();
    const opening = (retry
      ? invoke<Omit<TerminalOpening,"key">>("native_checkout_trust_open",{project,task,failure,attempt:id})
      : invoke<Omit<TerminalOpening,"key">>("native_project_setup_open",{project,attempt:id}))
      .then(info=>({...info,key:`native:checkout-trust:${id}`}));
    const attempt={id,opening};
    held.current=attempt; setShow(attempt); setError("");
    void opening.catch(e=>{ if(held.current===attempt){held.current=null; setShow(null); setError(errorMessage(e));} });
  }
  async function finish(again:boolean) {
    const attempt=held.current;
    if (!attempt || closing) return;
    setClosing(true);
    try {
      await closeSetup(attempt);
      if (held.current!==attempt) return;
      held.current=null;setShow(null);setClosing(false);
      if (again) retry?.();
    } catch(e) {
      if (held.current===attempt) {setError(errorMessage(e));setClosing(false);}
    }
  }
  if (!retry && !show && !error) return <Button size="sm" disabled={busy} onClick={open}>Set up checkout</Button>;
  return <section aria-label="Checkout setup" className="my-2 rounded border border-warning/50 p-3">
    <p className="font-body-md text-body-md">{show ? (retry ? "Answer Claude Code’s folder trust prompt below. After accepting, retry this task." : "If Claude asks, review the folder and answer its trust prompt. Close setup when finished.") : "Claude Code needs your permission to work in this project’s task checkout."}</p>
    {error && <p role="alert" className="font-body-md text-body-md text-error">{error}</p>}
    {show ? <>
      <div className="my-2 h-64"><TerminalPane key={show.id} open={()=>show.opening} active label="Claude Code checkout setup" /></div>
      {retry && <Button size="sm" disabled={busy || closing} onClick={()=>void finish(true)}>Retry task</Button>}
      <Button size="sm" disabled={closing} onClick={()=>void finish(false)}>Close setup</Button>
    </> : <Button size="sm" variant="primary" disabled={busy} onClick={open}>{retry ? "Trust checkout" : "Set up checkout"}</Button>}
  </section>;
}
