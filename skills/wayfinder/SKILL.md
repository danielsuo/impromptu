---
name: wayfinder
description: Plan a huge chunk of work (more than one agent session can hold) as a shared map of decision tickets on a local or remote tracker, and resolve them one at a time until the way to the destination is clear.
---

A loose idea has arrived, too big for one agent session, and wrapped in fog: the
way from here to the **destination** isn't visible yet. Wayfinding is about
finding that way, not charging at the destination. This skill charts the way as
a **shared map** of **decision tickets** (questions whose resolution is a
decision, not slices of a build to execute) and resolves them one at a time
until the route is clear.

The destination varies per effort, and naming it is the first act of charting:
it shapes every ticket. It might be a spec to hand off and iterate on, a
decision to lock before planning starts, or a change made in place like a
data-structure migration. The map is domain-agnostic: engineering work, course
content, whatever fits the shape.

## Plan, don't do

Wayfinder is **planning** by default: each ticket resolves a decision, and the
map is done when the way is clear, with nothing left to decide before someone
goes and does the thing. The pull to just do the work is usually the signal
you've reached the edge of the map and it's time to hand off. An effort can
override this in its **Notes**, carrying execution into the map itself, but
absent that, produce decisions, not deliverables.

## Refer by name

Every map and ticket has a **name**: its title. In everything the human reads
(narration, the map's Decisions-so-far), refer to it by that name, never by a
bare id, number, or slug. A wall of `#42, #43, #44` is illegible; names read at
a glance. The id and link don't vanish; a name wraps its link, but they ride
*inside* the name, never stand in for it.

## The Map

The map is a single canonical root item labelled `wayfinder:map`. Its tickets
are child items of the map.

The map is an **index**, not a store. It lists the decisions made and points at
the tickets that hold their detail; a decision lives in exactly one place, its
ticket, so the map never restates it, only gists it and links.

### Supported Trackers

Default to the connected **Impromptu `Store`** whenever available (avoiding
unsolicited Markdown files in the repo). Otherwise use **GitHub Issues** if
configured, or **Local Markdown** as the offline fallback:

-   **Impromptu `Store`** *(default when connected)*: Create the map as a
    tag-native `goal` via `goal_upsert` tagged `wayfinder:map` (pass
    `origin_message_id` on human-originated work; no `Node.kind`). Keep the
    destination/status in `summary` (`<= 1024` chars); put longer map indexes in
    a linked `knowledge` item or `Store` node cited from `summary`. Create
    decision tickets via `task_create(goal_id="<goal>", required_approvals=0,
    tags=["wayfinder:<type>", "manual"])` (`step_of` edge; `manual` prevents
    coding auto-dispatch), and wire prerequisites via `depends_on` edges
    (`<dependent> --depends_on--> node:<prerequisite>`).
-   **GitHub Issues**: Store the map and tickets via `gh issue` labelled
    `wayfinder:map` and `wayfinder:<type>`, using sub-issues / tracked-by links
    or explicit `Blocked by #<n>` lines when native blocking is unavailable.
-   **Local Markdown** *(fallback when no tracker is connected)*: Store the map
    in `.wayfinder/<slug>/MAP.md` (or `WAYFINDER.md`) and child tickets in
    `.wayfinder/<slug>/tickets/T-NNNN-<slug>.md` with frontmatter (`id`, `type`,
    `status`, `assignee`, `blocked_by`).

### The map body

The whole map at low resolution, loaded once per session. Open tickets are
**not** listed: they are open child items, found by querying the tracker.

```markdown
## Destination

<what reaching the end of this map looks like: the spec, decision, or change this effort is finding its way to. One or two lines; every session orients to it before choosing a ticket.>

## Notes

<domain; skills every session should consult; standing preferences for this effort>

## Decisions so far

<!-- the index: one line per closed ticket, enough to judge relevance, then zoom the link for the detail the ticket holds -->

- [<closed ticket title>](link): <one-line gist of the answer>

## Not yet specified

<!-- see "Fog of war": in-scope fog you can't ticket yet; graduates as the frontier advances -->

## Out of scope

<!-- see "Out of scope": work ruled past the destination; closed, never graduates -->
```

### Tickets

Each ticket is a **child** of the map; the tracker's item id is its identity.
Its body is the question, sized to one 100K token agent session:

```markdown
## Question

<the decision or investigation this ticket resolves>
```

Each ticket carries a `wayfinder:<type>` label (`research`, `specify`, or
`task`; see [Ticket Types](#ticket-types)). Apart from `Store`-managed tags and
`manual` (to keep decision tickets out of auto-dispatch), add no implementation
triage labels such as `ready-for-agent`.

A session **claims** a ticket by assigning it **first**, before any work (in
`Store`, `task_update(..., claim_if_unassigned=true)`), so concurrent sessions
skip it. An open, unassigned ticket is unclaimed.

Blocking uses the tracker's **native** dependency (`depends_on` edges in
Impromptu `Store`, `blocked_by` frontmatter in Local Markdown). A ticket is
**unblocked** when every blocker is closed; the **frontier** is the open,
unblocked, unclaimed children.

Record the answer on resolution, not in the question body (see
[Work through the map](#work-through-the-map)); link created assets instead of
pasting them in.

## Ticket Types

Every ticket is **HITL** (worked *with* a human who speaks for themselves) or
**AFK** (agent-driven). Never answer a HITL ticket on the human's behalf.

-   **Research** (AFK): Surface facts outside the working directory (docs,
    third-party APIs, knowledge bases) that a decision waits on. Resolved by a
    subagent invoking `research`.
-   **Specify** (HITL, default): Interactive design-tree interview and spec
    convergence. Invoke `specify` (domain modeling, seam identification, and
    spec synthesis into the repo's canonical spec path, e.g. `specs/<slug>.md`;
    keep standalone ADRs rare).
-   **Task** (HITL or AFK): Prerequisite work required before a *decision* can
    be made (access, provisioning, inspecting sample data) — never delivering
    the destination. Drive AFK when possible; otherwise give the human a precise
    checklist (HITL). Record what was done and resulting facts (URLs, counts,
    credential locations).

### Goal Decision Prompts

When an unresolved design/intent question or HITL ticket waits on a human in
Impromptu `Store` (see `specs/tasks.md`), surface it as a goal decision instead
of leaving it buried in a ticket or Markdown:

-   Record the wait explicitly with `waiting:<target>` (`set_waiting_on`,
    emitting `wait.opened` / `wait.resolved`), transition the goal to
    `status="waiting_on_human"` via `goal_upsert` (or the task to
    `status="blocked"` via `task_update`), and post **one** concise 3-part
    decision packet (1-sentence blocker, 2–3 concrete options with recommended
    default, explicit question and what resumes next) on the discussion thread.
-   Only when `packages/tasks`'s `task_decide` tool is equipped in the session,
    record structured `body.decision` (`kind`:
    `question | choice | approval | escalation`, `question`, `options`,
    `resume_status`) via `task_decide` alongside `waiting:<target>` — never pass
    `status="needs_decision"` to `swarm`'s `task_update` (which accepts only
    `todo | in_progress | in_review | approved | blocked | done`). Never
    auto-clear a human wait when `depends_on` completes; on answer, record the
    outcome on the ticket, clear `waiting:<target>`, and resume the goal/task.

## Fog of war

The map is *deliberately* incomplete: don't chart what you can't yet see.
Record dim, in-scope areas that depend on open questions under **Not yet
specified**. Resolving a ticket clears the fog ahead, graduating newly sharp
questions into tickets until the route is clear and none remain.

**Fog or ticket?** Ask whether you can state the question precisely now, *not*
whether you can answer it now:

-   **Ticket** when the question is sharp, even if blocked.
-   **Not yet specified** when it isn't sharp yet; keep it coarse rather than
    pre-slicing. Exclude decided items, live tickets, and out-of-scope work.

## Out of scope

The destination fixes scope. Work consciously ruled past it belongs in **Out of
scope**, never **Not yet specified**; it never graduates unless the destination
is redrawn as a fresh effort.

When an existing ticket turns out to sit past the destination, **close it** (in
`Store`, `resolution="wontfix"`) and add one line under **Out of scope** (gist,
why, and link). Keep it out of **Decisions so far**, which tracks only the route
actually walked.

## Invocation

Two modes. Either way, **never resolve more than one ticket per session**, with
the exception of research tickets.

### Chart the map

User invokes with a loose idea.

1.  **Name the destination.** Invoke `specify` (Phase 1 interview) to pin down
    what this map is finding its way to: the spec, decision, or change. The
    destination fixes the scope, so it's settled first.
2.  **Map the frontier.** Interview **breadth-first** across the space to
    surface open decisions and the first steps takeable now. **If this surfaces
    no fog** (the way to the destination is already clear, the whole journey
    small enough for one session), you don't need a map. Stop and ask the user
    how they'd like to proceed.
3.  **Create the map** (label `wayfinder:map`): Destination and Notes filled in,
    Decisions-so-far empty, the fog sketched into **Not yet specified**.
4.  **Create the tickets you can specify now** as children of the map, then wire
    blocking edges in a **second pass** (tickets need ids before they can
    reference each other). Write cross-references in that pass too, with real
    ids. Wiring sorts them into the frontier and the blocked; everything you
    can't yet specify stays in **Not yet specified**.
5.  **Fire the research subagents.** For each `research` ticket just created,
    spin up a fresh-context subagent invoking `research` in parallel, capturing
    findings in a `Store` `knowledge` item when connected (otherwise a repo
    research note or throwaway `research/<name>` branch) linked from the ticket.
6.  Stop: charting is one session's work; it hand-resolves nothing. If the
    frontier is purely HITL in `Store`, bridge the next question via
    [Goal Decision Prompts](#goal-decision-prompts).

### Work through the map

User invokes with a map (file path, URL, node id, or issue number). A ticket is
**optional**: without one, pick the next frontier decision, not the user.

1.  Load the **map**: the low-res view, not every ticket body.
2.  Choose the ticket. If the user named one, use it. Otherwise take the first
    frontier ticket in order. **Claim it**: assign it before any work.
3.  Resolve it as the type its `wayfinder:<type>` label names (see
    [Ticket Types](#ticket-types)). **Zoom as needed**: fetch the full body of
    any related or closed ticket on demand; invoke whichever skills the
    `## Notes` block names. If in doubt, invoke `specify`.
4.  Record the resolution: write the answer on the ticket (comment / resolution
    section), **close** the ticket (in `Store`, `status="done"` with
    `resolution="no_code"`), and **append a context pointer** to the map's
    Decisions-so-far. If a HITL ticket remains unanswered, pause and surface the
    decision prompt on the `Store` goal instead of closing it.
5.  Add newly-surfaced tickets (create-then-wire); graduate any fog the answer
    has made specifiable, clearing each graduated patch from **Not yet
    specified** so it lives only as its new ticket. If the answer reveals that a
    ticket sits past the destination, **rule it out of scope** rather than
    resolving it on the route. If the decision invalidates other parts of the
    map, update or delete those tickets.

Concurrent sessions may work unblocked tickets in parallel, so expect the
tracker to change between reads.
