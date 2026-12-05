# Plan: contract tests and a dry run for automations

Status: agreed with the owner on 2026-12-04. Steps 1 to 4 built on 2026-12-04 (guide: `docs/contract-tests.md`).

## 1. Why

A contract now carries real business rules (automations with lookups, conditions and created records). Nothing checks them before a deploy except the contract's shape, and nobody can ask "what would this rule do to this record?" without it really happening. Tests for an app's rules do not belong in the engine's own test suite: they are about the app, and only a programmer can read or add them there.

## 2. Goals, non-goals

Goals:
- **Test cases beside the contract**, in plain files: the records that exist beforehand, an action, and what must be true afterwards.
- **`keelson test`** runs them against the contract in an empty scratch database and reports pass or fail with the reason. It never touches the app's data.
- **A dry run**: pick an automation and a record, and see what would happen, step by step (which steps run or are skipped and why, what each lookup found, what would be set or created), with nothing saved.
- **The same everywhere:** CLI, REST, MCP, and a Tests page in the Build group of the built-in UI.
- **The Tests page:** list and run cases; create a case with a form; try a rule on a real record; save that trial as a test case with names, addresses and phone numbers replaced by made-up ones, shown before it is kept.
- **Contract changes are guarded:** a proposed change shows the test results for the proposed contract in its report, before approval.
- The pre-deploy check of an app runs its tests.

Non-goals:
- Performance or load tests.
- Testing the UI's appearance.
- Mocking outside services (a connector entity's records are made in a test as the connector would make them).

Anti-goals:
- A test or a dry run that changes the app's data, sends a notification, or calls an outside service.
- Real customer data kept in a test case without the person seeing it.

## 3. Design

**A case** (YAML, one file may hold several):
```yaml
- name: a mail from a known contact is filed to that contact's customer
  given:
    Customer: [{ id: c1, name: Example Trading, customer_code: EXT }]
    Contact:  [{ id: p1, customer: c1, name: Dana, email: dana@example.test }]
  when:
    create: { entity: Mail, as: connector, data: { sender: Dana@Example.test, subject: Hello } }
  expect:
    Mail: { customer: c1, contact: p1, filing: FILED }
```
- `given`: records loaded first, as an import would (ids are local to the case).
- `when`: one action, or a list: `create`, `update`, a lifecycle move, or `run: <automation>` on a record; `as:` names a role, a person with roles, or `connector`. A fixed clock may be set.
- `expect`: field values on the acted record or on named records; counts of records of an entity; a refusal with its code; a notification sent to a role (recorded, never delivered).
- Automations triggered by the action run to completion inside the case before `expect` is read.

**Where cases live.** Files beside the contract (`tests/*.yaml`), and the server keeps them with each contract version, so a case made on the page and a case in a file are one list. `keelson pull` and `propose` carry them with the contract.

**The runner** uses an in-memory or temporary database per case, the real write path, the real access rules, and a recording stand-in for notifications, push and outside calls.

**The dry run** runs one automation for one record inside a transaction that is always rolled back, collecting a trace. On the live server it reads live records and writes nothing.

**Surfaces.**
- CLI: `keelson test [files]`, `keelson automation try <name> <record id>`.
- REST: list, save and delete cases; run all or one; dry run. Build scope to read and run; owner (or a proposed change) to save.
- MCP: the same, so an AI building a contract can run its tests.
- UI: Build > Tests, from the design-system components, with a capture script for its states.

## 4. Build steps

1. (built) Engine: case format, runner, `keelson test`, dry run and its trace, CLI. Tests of the runner itself.
2. (built) REST and MCP, cases kept with the contract version, results in the change report.
3. (built) The Tests page: Build > Tests, with the form, the text and the trial (`ui/fixtures/capture-tests.js` shows its states).