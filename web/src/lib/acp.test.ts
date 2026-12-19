import { describe, expect, it } from "vitest";

import { computeModeBSteps, deriveSubagentStatuses, type AcpEvent, type ModeBOverview } from "./acp";

describe("Mode B v2 ACP helpers", () => {
  it("tracks subagent statuses from subagent.update events", () => {
    const events: AcpEvent[] = [
      { seq: 1, session_id: "s1", turn_id: "t1", ts: "", type: "subagent.update", payload: { role: "narrator", status: "completed" } },
      { seq: 2, session_id: "s1", turn_id: "t1", ts: "", type: "subagent.update", payload: { role: "acting_director", status: "running" } },
    ];
    const map = deriveSubagentStatuses(events);
    expect(map.narrator).toBe("completed");
    expect(map["acting-director"]).toBe("running");
  });

  it("computes the 12 Mode B v2 steps and marks the first pending step active", () => {
    const overview: ModeBOverview = {
      episode: {
        id: "ep1",
        project_id: "p1",
        title: "Test",
        status: "storyboarded",
        production_mode: "code",
        blocked_reason: "",
        has_beats: true,
        has_script: true,
        scene_count: 10,
        clips_ready: 0,
        output_path: "",
      },
      cast: [{ name: "Victor Kane" }],
      acting: { scenes: [] },
      assets: [],
      specs_count: 0,
      specs_sample: [],
      package: null,
      packaging_review: null,
      qc_verdict: null,
      jobs: [],
      pending_tasks: [],
    };
    const steps = computeModeBSteps(overview);
    expect(steps).toHaveLength(12);
    expect(steps[0].done).toBe(true); // Beats
    expect(steps[3].done).toBe(true); // Cast
    expect(steps[4].label).toBe("Acting");
    expect(steps[4].active).toBe(true);
    expect(steps[5].active).toBe(false);
  });
});
