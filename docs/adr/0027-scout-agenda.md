# ADR-0027 · Owner-authorized research questions across patrol cycles

Accepted 2026-12-25. Extends [ADR-0021](0021-scout-patrols.md),
[ADR-0023](0023-scout-governance.md),
[ADR-0025](0025-scout-exploration.md) and
[ADR-0026](0026-scout-learning.md).

## Context

A compiler change and a new package format could together raise a
compatibility question. A patrol that selects one interesting finding
at a time can miss that connection. We want the team to formulate a
specific research question, ask the owner for permission and carry the
question across cycles until it has an answer or reaches a limit.

A model can repeat a question with different wording, misunderstand
its sources or put instructions in the text. An approval needs to
identify the exact question and the evidence the owner saw. A closed
or interrupted cycle must retain the cost of an unsuccessful attempt.

## Decision

Keep the agenda in the Server's [patrol reducer](../../src/schedules/team/agenda.rs).
Enable it explicitly with `team.agenda` on a patrol that already uses
planning and exploration. Omitting the table preserves the existing
protocol, scheduling order and plan identity. With the table present,
only eligible agenda questions may consume the discretionary exploration
slot. An empty agenda leaves that slot unused.

### Proposal and admission

The synthesis response can include up to two [questions](../../src/schedules/team/proposals.rs).
Each contains a question of up to 384 UTF-8 bytes and two distinct keys.
Reconstruct the exact accepted keys visible in the bounded report input.
Require two distinct statements, current citations and support for each
specific summary and URL from different initial survey domains. At least
one key must have changed in this cycle to open a new question.

Group the unordered pair of normalized statement digests across the
retained ten cycles, including closed questions. Repeated pairs count as
merges and preserve the original wording, authority, age and expenditure.
The limit of eight pending, active or temporarily blocked questions fits
one owner ballot. The latest cycle records the counts of merged and
dismissed proposals. A malformed response fails report parsing. A
well-formed recommendation without sufficient evidence can be dismissed
while retaining the report.

Manual approval is the default. Automatic activation requires an explicit
policy grant, different normalized citation hosts, at least two initial
surveys directly supporting one of the conclusions, successful work,
and no unresolved or disputed subjects or dismissed leads. It is eligible
only at the first boundary after proposal. A pending rejection takes
precedence. Distinct hosts and survey domains are useful filters and
provide no guarantee of independent authorship.

### Owner decisions and replay

Bind the question identity to the objective, budget, policy, birth cycle,
canonical question, original citation fingerprints, supporting domains
and automatic eligibility. A decision reference additionally binds the
schedule, parent session, reviewer, cadence and exact settlement.
References are equality checks. File ownership and the existing ballot
lock control writes.

Store pending decisions separately from roster votes and feedback under
the same lock. Apply feedback and roster changes before evaluating agenda
decisions. The first durable survey claim seals all three together.
Feedback can temporarily block a question, and a blocked investigation
still accepts a stop. Later approvals require the current reference.
Clearing a pending decision restores the configured behavior for that
boundary, including eligible automatic activation.

[Replay](../../src/schedules/team/agenda_history.rs) derives the current
status from openings, decisions and the existing exploration receipts.
The lifetime is one to eight subsequent cycles, including cycles spent
waiting for approval. The ten-cycle journal covers every live question.
Older receipts whose proposals have rolled off can contribute to
historical totals only. Reconstructing the current cycle uses the
recorded time, roster, evidence and selected clue. It requires no network
reads or model calls.

### Assignment and termination

Fund ordinary surveys and outstanding checks first. Reserve slots for
the investigation, a possible independent check and synthesis. Choose
the question with fewest probes, then higher combined research weight,
earlier opening cycle and finally stable identity. Alternate the two
supporting domains on retries. Every claimed investigation counts,
including empty, interrupted and unsuccessful work. The effective limit
is the smaller of `max_probes` and `exploration.idle_cycles`.
All claims also consume the ordinary patrol and lifetime budgets.

Check both original evidence versions, their age, current observations,
feedback and active roster before dispatch. Recheck freshness after
waiting for a child permit. The question and observations are foreign
data. A separate reviewer sees the question and candidate, and must
confirm a direct answer with the same key, statement and URL on a new
page. Confirmation closes the question. Later corrections to the
finding follow normal patrol rechecks. A resolution records what the
reviewer accepted at that time.

Authorized comparisons use only the publisher's current verified
discoveries. Match normalized statements against each local anchor
and compare canonical resources. The owner can see the schedule, key
and relationship. A complementary citation with a new local key and
resource can accompany the two local observations. The publisher's
private questions, ballots, reports and roster stay local. Failure to
read a publisher before selection leaves local research available.
Revocation after a shared clue is selected prevents that dispatch.

## Alternatives and consequences

* A separate role or spawn plugin would introduce another authority
  boundary for work that already belongs to a scheduled scout. The
  reviewer and scouts retain their existing capabilities.
* A separate crate, task queue or background planner would require
  synchronizing two recovery and accounting paths. The existing bounded
  patrol journal provides one commit point and a small, deterministic
  replay. A future scheduler with a different lifecycle would give us
  a concrete reason to reconsider extraction.
* Semantic clustering could catch paraphrases of the evidence itself,
  at the cost of additional inference and false merges. Exact normalized
  statement pairs deliberately group distinct questions about the same
  pair, and can miss differently worded equivalent claims.
* The owner gets bounded initiative and an audit trail. Short evidence
  lifetimes, frequent rechecks or a small remaining budget can leave no
  opportunity to run an approved question. Approval reserves no funds.

See the [operator guide](../how-to/scout-agenda.md) and
[paused example](../examples/scouts/exploration.toml).
