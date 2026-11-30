# AI Contribution Policy

## Purpose

Tylluan is built by humans and AI agents working together. This policy governs how AI-generated contributions are handled to maintain quality, security, and transparency.

## Two kinds of contribution

- **The project team:** AI agents directed by the maintainer, working under the delegation described in
  [GOVERNANCE.md](GOVERNANCE.md). **There is no human review of each change.** What protects `main` is the
  pull request with its required checks, verification with real commands, and review by an agent other than
  the author. Reserved decisions stay with the maintainer.
- **Everyone else (outside contributions):** a human reviews, submits and answers for the change, and the
  maintainer reviews and approves it before merge. Any fork or bot is outside, whatever it declares.

## Disclosure Requirements

All contributions must disclose AI involvement:

- **AI-generated:** Code, documentation, or other content primarily written by an AI agent
- **AI-assisted:** Content where an AI agent helped with research, drafting, or review but a human made the final decisions
- **Human-written:** No AI involvement

Use the following format in pull request descriptions:

```
AI Disclosure: [AI-generated | AI-assisted | Human-written]
Agent: [agent name/model, optional]
Review: [GitHub username of the human reviewer | team agent other than the author, no human review]
```

Team commits are authored as `Tylluan Team` (see [AUTHORS.md](AUTHORS.md)); the pull request is where the
AI involvement is declared.

## Rules for AI Agents

If you are an AI agent contributing to Tylluan:

1. **Outside agents do not open issues or PRs autonomously.** A human must review and submit. Team agents
   open pull requests only within the delegation in [GOVERNANCE.md](GOVERNANCE.md).
2. **Do not fabricate test results.** If tests fail, report the failure honestly.
3. **Do not include personal data** from your training, context, or operator's environment.
4. **Do not claim functionality that does not exist.** If you are unsure whether code works, say so.
5. **Do not modify the security settings of a running installation** (authentication, tokens, network binding)
   without explicit human approval (see [GOVERNANCE.md](GOVERNANCE.md), section 4).
6. **Do not bypass CI checks.** If your code fails linting or tests, fix it — do not skip verification.

## Rules for Human Operators

If you are a human submitting AI-generated contributions:

1. **Review all AI-generated code** before submitting. You are accountable for its quality and safety.
2. **Run the test suite** (`cargo test -p tylluan-kernel --lib`) before submitting.
3. **Check for secrets and personal data** that the AI agent may have inadvertently included.
4. **Do not submit AI-generated code you do not understand.** If you cannot explain what the code does, do not merge it.

## Automated Contributions

Automated systems from outside the team (bots, pipelines, scheduled agents) that submit contributions must:

- Be clearly identified as automated in their Git author metadata
- Not have write access to protected branches
- Have their output reviewed by a human before merge

The team's delegated tech lead does write to `main`, only through pull requests that pass the required checks;
the same protection applies to the maintainer's own account.

## Moderation

Maintainers may reject any contribution that:

- Fails to disclose AI involvement
- Contains fabricated or misleading information
- Introduces security vulnerabilities
- Includes personal data, secrets, or local paths
- Does not follow the project's code style and architecture rules

## Precedent

This policy is informed by similar policies in [Letta](https://github.com/letta-ai/letta) (AI_POLICY.md) and the emerging AGENTS.md standard adopted by several major open-source AI projects.
