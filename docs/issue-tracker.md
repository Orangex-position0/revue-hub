# Issue Tracker

Tracker: GitHub Issues
Repository: Orangex-position0/revue-hub

## Issue Naming

Use concise English titles.

Format:

- Spec: <release or feature>
- Feature: <user-visible capability>
- Bug: <broken behavior>
- Chore: <maintenance task>
- Docs: <documentation task>

Examples:

- Spec: Revue Hub v0.2.0 P0 hardening
- Feature: Add OpenAI-compatible models endpoint
- Feature: Add Admin Token sign-in session
- Bug: Reject expired Virtual Keys before routing
- Docs: Add GitHub issue tracker labels

## Labels

### Type

- type:feature: new functionality
- type:bug: defect or incorrect behavior
- type:refactor: internal restructuring without behavior changes
- type:docs: documentation-only changes
- type:chore: maintenance, tooling, or dependency work

### Status

- status:needs-spec: requirements or acceptance criteria are incomplete
- status:ready-for-agent: specification is complete and ready for implementation
- status:blocked: waiting for a dependency or decision

### Priority

- priority:p0: must land for the target release
- priority:p1: should land if capacity allows
- priority:p2: later or needs stronger signal

### Area

- area:backend: Rust gateway, proxy, storage, migrations
- area:frontend: Admin Web Console
- area:api: OpenAI-compatible API surface
- area:security: authentication, authorization, secrets, policy
- area:observability: logs, metrics, tracing
- area:docs: documentation and planning artifacts
