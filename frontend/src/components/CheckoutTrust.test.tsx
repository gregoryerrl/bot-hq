import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { expect, it, vi } from "vitest";
import { CheckoutTrust } from "./CheckoutTrust";

vi.mock("@tauri-apps/api/core",()=>({invoke:vi.fn()}));
vi.mock("./TerminalPane",()=>({TerminalPane:()=> <div>Interactive setup</div>}));

it("closes the exact setup terminal before retrying the original task",async()=>{
  let resolve!:()=>void;
  vi.mocked(invoke).mockImplementation(async method => method==="native_checkout_trust_open"
    ? {terminal:14,end:0,snapshot_b64:""} : new Promise<void>(r=>{resolve=r;}));
  const retry=vi.fn();
  const view=render(<CheckoutTrust project="pilot" task={12} failure={31} busy={false} retry={retry}/>);
  fireEvent.click(screen.getByRole("button",{name:"Trust checkout"}));
  expect(invoke).toHaveBeenCalledWith("native_checkout_trust_open",expect.objectContaining({project:"pilot",task:12,failure:31}));
  fireEvent.click(screen.getByRole("button",{name:"Retry task"}));
  await waitFor(()=>expect(invoke).toHaveBeenCalledWith("native_checkout_trust_close",expect.objectContaining({terminal:14})));
  expect(retry).not.toHaveBeenCalled();
  await act(async()=>resolve());
  expect(retry).toHaveBeenCalledTimes(1);
  view.unmount();
});

it("closes a late opening after navigation without starting anything",async()=>{
  let opened!:(value:unknown)=>void;
  vi.mocked(invoke).mockImplementation(async method=>method==="native_checkout_trust_open"?new Promise(r=>{opened=r;}):undefined);
  const retry=vi.fn();
  const view=render(<CheckoutTrust project="pilot" task={12} failure={31} busy={false} retry={retry}/>);
  fireEvent.click(screen.getByRole("button",{name:"Trust checkout"}));
  view.unmount();
  opened({terminal:15,end:0,snapshot_b64:""});
  await waitFor(()=>expect(invoke).toHaveBeenCalledWith("native_checkout_trust_close",expect.objectContaining({terminal:15})));
  expect(retry).not.toHaveBeenCalled();
});

it("opens and closes project setup with no task or retry", async () => {
  vi.clearAllMocks();
  vi.mocked(invoke).mockImplementation(async method=>method==="native_project_setup_open"?{terminal:16,end:0,snapshot_b64:""}:undefined);
  const view = render(<CheckoutTrust project="pilot" busy={false}/>);
  fireEvent.click(screen.getByRole("button",{name:"Set up checkout"}));
  expect(invoke).toHaveBeenCalledWith("native_project_setup_open",{project:"pilot",attempt:expect.any(String)});
  expect(screen.queryByRole("button",{name:"Retry task"})).toBeNull();
  fireEvent.click(screen.getByRole("button",{name:"Close setup"}));
  await waitFor(()=>expect(screen.getByRole("button",{name:"Set up checkout"})).toBeTruthy());
  expect(vi.mocked(invoke).mock.calls.map(([name])=>name)).toEqual(["native_project_setup_open","native_checkout_trust_close"]);
  view.unmount();
});
