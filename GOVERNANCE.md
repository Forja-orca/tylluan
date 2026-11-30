# Governance

Who decides what in Tylluan. It describes how the project actually works today.

## 1. Final responsibility

The maintainer (`Forja-orca`) answers for every decision and for what is published. Delegating a task does not
delegate the responsibility, and any delegation can be revoked.

Tylluan is built by a team of AI agents directed by one person. **There is no human review of each change.**

## 2. Roles

| Role | May | May not |
|---|---|---|
| Maintainer (human) | everything; approves reserved decisions; revokes delegations | |
| Tech lead (delegated agent) | assign work, review, merge into `main` through pull requests | take reserved decisions; be the only reviewer of its own code |
| Team agent | propose, implement, measure, review another agent's work | merge, publish releases, decide scope |

## 3. How a change reaches `main`

1. Always a pull request, merged by rebase. The required checks must pass; there are no direct or forced pushes,
   and this applies to the maintainer's account too.
2. Nobody signs off their own work: author and reviewer differ. Security-sensitive changes are re-verified by the
   tech lead, including a mutation check (remove the protection and the test must fail).
3. A claim without the command that produced it, and its output, is not evidence.
4. The pull request declares AI involvement and who reviewed it (see [AI_POLICY.md](AI_POLICY.md)).

What GitHub enforces is the pull request and the required checks. Review by another agent and the limits of each
role are team rules: the platform does not enforce them (one write account, zero required approvals).

## 4. Reserved to the maintainer

Security of a running installation (authentication, tokens, network binding, development mode, restarts);
approving or changing an architecture decision record; releases; product scope and removals; the license; new
dependencies or third parties that add risk; exceptions to a security advisory; deleting data or rewriting published
history; changing this file or `AI_POLICY.md`.

A one-off delegation of a reserved decision is valid only if it is written down, with its conditions.

## 5. When the maintainer is away

Reversible work continues: review, measure, prepare, and merge non-reserved changes that pass the checks. Reserved
decisions wait. For an exploitable vulnerability the tech lead may apply a narrow, reversible mitigation and record
it; it may not publish a release.

## 6. Continuity

There is a single human maintainer. If the maintainer abandons the project, delegations end and merging stops;
anyone may fork the project under its
[license](LICENSE). See [ADR-005](docs/reference/adr/ADR-005-governance.md).

## 7. Outside contributions

A contribution is the team's only if it comes from a branch of this repository pushed by the account the
maintainer controls. Anything else, including forks and bots, is outside, whatever it declares. **Every outside
pull request is reviewed and approved by the human maintainer before it is merged.**

Read [CONTRIBUTING.md](CONTRIBUTING.md), discuss first anything that touches a reserved decision, and include the
verification commands with their output. Report security problems as described in [SECURITY.md](SECURITY.md), not
in a public issue.
