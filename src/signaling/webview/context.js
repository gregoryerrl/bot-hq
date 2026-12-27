// The context read: route, session and viewport, no guards, no effect. The
// session is the session page's: the classic one, the classic one the Relay
// shell hosts under `/relay/classic`, or Relay's own `/relay/sessions/<id>`
// (as `guard.js` reads it).
((args) => {
  const route = location.pathname;
  const m = /^(?:\/relay(?:\/classic)?)?\/sessions\/([^/]+)/.exec(route);
  return { outcome: "done", ok: true, matched: true, route, session_id: m ? decodeURIComponent(m[1]) : null,
    viewport: { width: window.innerWidth, height: window.innerHeight, scale: window.devicePixelRatio },
    lease_gen: typeof window.__bhq_lease_gen === "number" ? window.__bhq_lease_gen : 0 };
})
