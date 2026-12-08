-- Approval of change sets by people who are not administrators (ADR-015) and
-- enforced agent budgets (ADR-010 follow-up, ADR-015).

-- The highest risk class of change set a holder of the role may approve:
-- 'none' (default), 'instant', 'rewrite' or 'destructive'. Permission
-- changes always need an administrator; administrators need no ability.
ALTER TABLE ochna_roles
    ADD COLUMN IF NOT EXISTS approve_change_sets text NOT NULL DEFAULT 'none';
ALTER TABLE ochna_roles DROP CONSTRAINT IF EXISTS ochna_roles_approve_valid;
ALTER TABLE ochna_roles ADD CONSTRAINT ochna_roles_approve_valid
    CHECK (approve_change_sets IN ('none', 'instant', 'rewrite', 'destructive'));

-- Budget on MCP tool calls per UTC day (max_runs_per_day counts change set
-- proposals; max_tokens_per_day stays stored only: Ochna cannot see tokens).
ALTER TABLE ochna_agents ADD COLUMN IF NOT EXISTS max_tool_calls_per_day integer;
ALTER TABLE ochna_agents DROP CONSTRAINT IF EXISTS ochna_agents_tool_calls_positive;
ALTER TABLE ochna_agents ADD CONSTRAINT ochna_agents_tool_calls_positive
    CHECK (max_tool_calls_per_day IS NULL OR max_tool_calls_per_day >= 0);

-- Daily usage counters, one row per agent and UTC day. Updated with atomic
-- upserts, so concurrent requests never overshoot a budget.
CREATE TABLE IF NOT EXISTS ochna_agent_usage (
    agent_id          uuid    NOT NULL REFERENCES ochna_agents (id) ON DELETE CASCADE,
    day               date    NOT NULL,
    proposals         integer NOT NULL DEFAULT 0,
    tool_calls        integer NOT NULL DEFAULT 0,
    proposals_denied  integer NOT NULL DEFAULT 0,
    tool_calls_denied integer NOT NULL DEFAULT 0,
    PRIMARY KEY (agent_id, day)
);
