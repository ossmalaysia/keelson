# Keelson — Product Intents

> Working name: **Keelson** (placeholder, trademark/domain not yet checked).
> Status: v0 draft for internal review · Owner: Jazz Tong · Anchor Sprint · 28 Nov 2026
> Companion: `spec.md` (technical specification). Every intent below maps to spec sections.

---

## 1. Why this exists

AI can now build working apps in minutes (Claude artifacts, "Install as app", Lovable, Bolt, Replit, Claude Code). The UI part is largely solved. The **business logic and data layer are not**:

- Business rules and calculations are re-derived from prose on every regeneration, so they drift.
- Regeneration can break or destroy data (e.g. Replit's July 2025 production database deletion).
- Data gets locked into one builder's backend (e.g. Lovable has no automatic migration between its built-in backend and your own Supabase).
- Artifact storage is a key-value store, not a governed data model.

**Keelson's intent:** give AI a stable, governed, machine-checkable foundation for the app's logic and data. The AI extends the app by proposing changes to a **contract**, a human approves them, and the engine applies them safely at runtime. Any UI (built-in grid/form, Claude, ChatGPT, custom front-end) connects through **API** and **MCP**.

One line: **"The contract is the app. AI proposes, owners approve, the engine enforces."**

## 2. Who it is for

| Persona | Description | What they want |
|---|---|---|
| **P1 Business owner / executive** | Runs an SME (e.g. a 20–200 staff Malaysian distributor). Not a developer. | Get a working CRM or ops backend fast; ask AI for new fields/rules; approve changes in plain language; never lose data. |
| **P2 Developer / agency engineer** | Builds for clients (e.g. Anchor Sprint). Fluent in git, APIs, AI coding tools. | A reliable backend they don't rebuild per project; contract in git; custom UIs on a stable API/MCP; safe AI-assisted changes. |
| **P3 Staff user** | Sales, ops, finance staff using the app daily. | Simple grid and forms; ask "why?" and get a real answer; use Claude/ChatGPT against their data within their permissions. |
| **P4 AI client** | Claude, ChatGPT, Claude Code, agents. Acts on behalf of P1–P3. | Discoverable, typed tools; clear permissions; explanations it can trust; a safe way to propose changes. |
| **P5 Integrator** | Zapier/n8n, ERP, MyInvois e-invoicing, mobile apps. | Plain REST + webhooks with a stable OpenAPI contract. |

v1 primary: **P1 + P2 together** (an agency developer sets up, an owner extends and approves). Self-serve "anyone" is later.

## 3. Product principles

1. **Contract is the single source of truth.** Schema, rules, calculations, lifecycle, policies, events and simple UI live in one versioned contract. Nothing important hides in prompts or UI code.
2. **AI proposes, humans approve, engine enforces.** AI never applies changes. Permissions are enforced once, in the engine, for every surface.
3. **Same engine, everywhere.** One Rust binary runs locally (SQLite, stdio MCP) and in the cloud (Postgres, HTTP MCP). Only adapters change.
4. **Runtime, not rebuild.** Approved changes are loaded live without restart. Only engine upgrades restart.
5. **Never lose data.** Additive-first migrations, dry-run before apply, delayed destructive steps, versioned history, rollback.
6. **Explain from facts.** "Why" answers come from engine traces, not AI guesses.
7. **Light by default.** Built-in UI is forms and grids only. Rich UI is built outside on API/MCP.
8. **Extensible by design.** Storage, auth, AI provider, functions and templates are swappable through defined extension points.
9. **Local-first data residency.** Region, encryption and AI data-sharing are explicit settings (PDPA 2010).
10. **Open source.** Engine, contract format, CLI, built-in UI and the Claude Skill are open source. The contract format is published as a versioned JSON Schema so any tool or AI can read and write it. Licence: **Apache-2.0** (permissive, explicit patent grant, enterprise-friendly), decided 28 Nov 2026. Anchor Sprint's commercial edge is templates, delivery, hosting and support, not closed code.

## 4. Non-goals (v1)

- Not a front-end builder: no dashboards, charts, custom pages or theming.
- Not a general-purpose programming platform: no arbitrary user code in v1 (sandboxed WASM functions come later).
- Not multi-database switching at launch: Postgres + SQLite only; the storage profile exists so more engines can be added.
- Not an identity provider: the engine validates tokens; issuing them is delegated to an external IdP in cloud mode.
- Not an analytics warehouse: views are operational queries, not BI.
- Not autonomous AI: no change goes live without a human approver.

## 5. Core model in one picture

```
Two capability levels × three surfaces, one permission system

              │ Use (operate the app)          │ Build (change the app)
──────────────┼────────────────────────────────┼─────────────────────────────────
UI            │ Grid, form, commands, Explain  │ AI chat, preview, diff, approve
API (REST)    │ Records, commands, views,      │ Change requests: propose,
              │ explain endpoints              │ validate, preview, approve
MCP           │ Command/view/record tools,     │ Studio tools: propose_change,
              │ explain_* tools                │ simulate_impact, preview_change…
──────────────┴────────────────────────────────┴─────────────────────────────────
Default scope for every key/client: use.  build scope: explicit grant, Owner/Developer only.
```

App shell: **Use** mode + **Build** mode + **Settings** page. CLI and MCP outside the app.

## 6. User intents

Format: **ID · actor · intent** → expected behaviour → acceptance criteria → spec reference.

### A. Start

**I-01 · P2 · Create a backend from a template**
Run `keelson init --template crm` locally, get a working CRM (entities, rules, grid/forms, API, MCP) in minutes.
- AC: one command produces a valid contract, SQLite DB, running server with REST + MCP (stdio) + UI.
- AC: `keelson validate` passes; template tests pass.
- Spec: §15 CLI, §4 Contract, §16 Templates.

**I-02 · P1 · Describe a backend in words**
Owner types "I need a CRM for my trading company: companies, contacts, deals, follow-up tasks". AI drafts a contract, owner previews and approves.
- AC: draft contract compiles; preview environment shows grid/forms with sample data; nothing goes live before approval.
- Spec: §12 Build mode, §11 Change management.

**I-03 · P2 · Promote local to cloud**
Developer pushes a tested contract from local to a cloud environment.
- AC: same contract runs unchanged on Postgres; promotion goes through change management with migration plan.
- Spec: §15 Environments, §11.

### B. Use

**I-10 · P3 · Work with data in a grid and form**
Sort, filter, inline edit, bulk import/export, run commands from buttons.
- AC: every edit goes through the engine (policies, invariants, rules run). Hidden fields never render. Import reports row-level errors.
- Spec: §10 UI, §6 Runtime.

**I-11 · P3 · Ask why**
Click "Explain" on a value, a flag or a blocked action: "Why is this deal flagged?", "Why can't I move this to Won?"
- AC: answer is built from the engine trace (decision rows matched, expression steps, policy that denied, guard that failed). AI only phrases it. No data outside the user's permissions appears.
- Spec: §13 Explain & trace.

**I-12 · P3/P4 · Use Claude or ChatGPT on my data**
Connect Claude via MCP: "log a call with Acme and move the deal to Proposal".
- AC: AI acts on behalf of the user with the user's permissions only. Destructive tools ask for confirmation. Every action is audited with surface + client + user.
- Spec: §9.2 MCP, §8 Access.

**I-13 · P5 · Integrate a system**
ERP pulls won deals; Zapier creates leads; webhook fires on DealWon.
- AC: OpenAPI spec always matches the live contract; webhooks are signed, retried and carry the contract version; additive contract changes never break existing clients.
- Spec: §9.1 REST, §9.3 Webhooks.

### C. Build (extend)

**I-20 · P1 · Add a field or rule by asking**
"Add deal probability and flag deals over RM50k with no activity for 14 days."
- AC: AI produces a change request (fields, computed, automation, tests). Validator compiles, classifies, runs tests and a dry run. Owner sees a plain-language diff with impact ("12 open deals will be flagged now"). Approve → live without restart.
- Spec: §11, §12.

**I-21 · P1 · Simulate before deciding**
"What if the discount approval threshold goes from 15% to 20%?"
- AC: engine evaluates the proposed rule against existing records and reports affected counts and examples, without changing data.
- Spec: §12.3 Simulation.

**I-22 · P1/P3 · Adjust the grid or form**
"Put deal value next to stage", "Add a 'Closing this month' view", "Show discount button to managers only".
- AC: layout changes (columns, sections, views) are the low-risk `ui` class with instant preview; "show button to managers only" is a policy change (`logic` class). Personal views need no approval. Field visibility still follows policies.
- Spec: §10, §11.3.

**I-23 · P2 · Edit the contract as code**
Toggle "Show contract" in Build mode, or edit YAML in git and use `keelson diff / validate / propose`.
- AC: UI edits and git edits produce the same change-request object; approvals and audit are identical.
- Spec: §11, §15.

**I-24 · P1/P2 · Roll back**
"Undo yesterday's change."
- AC: logic-only and additive changes roll back instantly. Breaking changes roll back safely until their contract phase; dropped data is only removed after the grace period and backup.
- Spec: §11.6.

**I-25 · P2 · Upgrade the base template without losing customisations**
CRM core v3 → v4 while the client has their own extensions.
- AC: base and client layers re-merge; conflicts surface as a change request; nothing is silently overwritten.
- Spec: §4.14 Layers, §16.

### D. Govern

**I-30 · P1 · Control who can do what**
Roles, record-level ("sales sees own deals"), field-level ("hide cost"), approval rules ("discount > 15% needs manager").
- AC: rules apply identically in UI, API and MCP. A policy check tool can answer "can any Sales user see cost?".
- Spec: §8.

**I-31 · P1 · Control AI access**
Grant ChatGPT read-only, internal agent read-write, only Owner gets build scope. Choose what data goes to the AI provider.
- AC: per-client scopes and tool allowlists; build tools invisible without build scope; AI data-sharing level setting (schema only / masked sample / full).
- Spec: §8.6, §8.7, §12.5.

**I-32 · P1 · Keep data in Malaysia**
- AC: storage profile pins database and file region; AI provider data-sharing is explicit; PII fields can be encrypted at rest and masked.
- Spec: §7.4, §17.

**I-33 · P1/P2 · Audit everything**
- AC: every write, command, explanation request, AI proposal and approval is logged with who, on behalf of whom, surface, client and contract version.
- Spec: §14.

### E. Operate

**I-40 · P2 · Run locally and in cloud with the same engine**
- AC: single binary; profile switches storage, MCP transport, auth, queue, files; contract runs unchanged.
- Spec: §15.

**I-41 · P2 · Extend the engine**
Add a storage engine, auth provider, AI provider, event sink or (later) a WASM function without forking the core.
- AC: documented Rust traits; adapters register via profile config; core contract format unchanged.
- Spec: §16.

## 7. Success measures (to validate, not yet measured)

| Measure | Target for v1 pilot |
|---|---|
| Time from template to working CRM backend (P2) | < 30 minutes |
| Owner-requested field/rule change, request → live (P1) | < 10 minutes incl. approval |
| Data loss incidents from AI-driven changes | 0 |
| Rework hours on 3 real apps vs plain AI generation | Materially lower (see validation plan) |
| Explain answers traceable to engine facts | 100% |

## 8. Validation plan (before heavy build)

1. **Regeneration test:** rebuild 3 real apps twice (plain AI generation vs Keelson contract + MCP). Measure schema drift, broken calculations, rework hours.
2. **Demand test:** 5–10 conversations with SME clients on a governed AI app offering (data residency, audit, exit path). No pricing or timeline commitments until confirmed in writing.
3. **Ecosystem test:** publish the contract format and a Claude Skill as open source; ship one demo (e.g. CRM or SST calculator) and track interest.

## 9. Open product questions

1. ~~Licence and governance~~ Decided 28 Nov 2026: Apache-2.0, Anchor Sprint-led, contributions under DCO (no CLA). Still open: whether a hosted Keelson Cloud is offered later.
2. First template beyond CRM: e-invoicing (MyInvois), inventory, or service desk?
3. Approval model for small teams where owner = developer = only user: allow self-approval with a cooling-off delay?
4. Pricing unit for hosted version (per app, per seat, per record volume) — not decided.
