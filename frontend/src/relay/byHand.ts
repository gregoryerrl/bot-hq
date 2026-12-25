/**
 * Did a hand make this event? The window tools an agent can hold act by script
 * (`el.click()`, `dispatchEvent(new …)` in `src/signaling/webview/`), and a
 * browser does not trust such events. Find in record does nothing on them, so
 * no agent searches every session at once through the user's window.
 *
 * One function in a file of its own, with nothing that turns it off: tests,
 * whose events are not trusted either, replace it with the runner's module mock.
 */
export const byHand = (event: Event): boolean => event.isTrusted;
