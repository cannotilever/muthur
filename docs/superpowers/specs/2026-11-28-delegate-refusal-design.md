# Refuse delegation when the agent account is not ready

**Status:** approved 2026-11-28. Small change.

## Intent

When the startup agent-account probe fails, the science officer has no `run`
tool. Its only extras over MUTHUR are the network checks (`ping`,
`traceroute`, `dns_lookup`, `port_check`, `http_check`), which the operator
accepts losing. MUTHUR should say so up front instead of handing off a task
the officer cannot do with commands.

## Behaviour

- **When:** the startup probe (`tools::shell::probe`, run once in
  `run.rs`) gave anything other than `Probe::Ready`: `AccountOffline` or
  `NotIsolated`. No re-probe; a restart picks up a fixed firewall.
- **Effect:** the persona's `delegate` call is answered at once and no child
  turn starts.
  - The screen shows the harness line `<LABEL> UNAVAILABLE — SPECIAL ORDER 947`,
    `<LABEL>` being `[agent] label` (as `NO RESPONSE FROM <LABEL>` is built).
  - The persona's tool result is that same text, `is_error: true`, so MUTHUR
    answers in character.
  - No delegation record is appended to the chat log.
- **Unchanged:** `/DIRECT` still opens, and its banner gives the real reason
  (`AGENT NETWORK NOT ISOLATED — SEE DEPLOY` etc.); `run` stays withheld;
  the persona keeps the `delegate` tool (removing it would leave MUTHUR
  unable to explain).

## Approaches

- **Refuse at the delegate call, from the startup probe (chosen).** Simple,
  in-universe, real reason one `/DIRECT` away.
- Re-probe before each delegation: picks up changes mid-session, but needs an
  async check and a waiting state. The operator is fine restarting.
- Drop `delegate` from the persona when the probe fails: MUTHUR could never
  say why.
- Warn and delegate anyway: the officer would only add network checks.

## Tests

- A refused delegation for each failed probe: harness line shown, persona
  result is the refusal (error), no child request, no delegation logged, the
  persona turn carries on, and the line survives redisplay.
- A passing probe delegates as before (covered by the existing tests).

## Left to the builder

Where the check sits in `delegate` (`src/muthur/turn.rs`), relative to the
existing readiness check; the constant's name.
