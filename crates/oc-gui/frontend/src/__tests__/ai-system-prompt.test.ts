import { describe, expect, it } from "vitest";
import {
  buildSystemPrompt,
  needsProjectSource,
  noteTokens,
  PROJECT_NOTE_MAX_CHARS,
  PROJECT_NOTE_TOKEN_BUDGET,
  type SkillRef,
} from "../ai/system-prompt";
import type { ToolDef } from "../ai/wire";
import type { ModelCapabilities } from "../ai/config";

const capabilities: ModelCapabilities = {
  text: true, audioIn: false, audioOut: false, nativeToolCalling: true, streaming: true,
};
const def = (name: string, area: string, properties: Record<string, any> = {}, required: string[] = []): ToolDef =>
  ({name, description:name, area, inputSchema:{type:"object",properties,required,additionalProperties:false}});
const ctx = {
  projectName: "Test", projectDsl: "@project", tempo: 120, timeSig: "4/4", key: "C major",
  trackCount: 1, busCount: 0,
};
const tools = (): ToolDef[] => [
  def("project_extract", "project", {path:{type:"string"}}, ["path"]),
  def("render_range", "render", {path:{type:"string"},start:{type:"number"},end:{type:"number"},stems:{type:"boolean"}}, ["path","start","end"]),
  def("audition_range", "render", {path:{type:"string"},start:{type:"number"},end:{type:"number"},tracks:{type:"array",items:{type:"integer"}}}),
  def("audio_analyze", "analysis", {path:{type:"string"}}, ["path"]),
  def("analyze_notes", "analysis", {path:{type:"string"},start:{type:"number"},end:{type:"number"},min_confidence:{type:"number"},max_notes:{type:"integer"},tempo:{type:"number"},time_signature:{type:"string"},quantize:{type:"boolean"},project:{type:"string"}}, ["path"]),
  def("separate_stems", "analysis", {path:{type:"string"},mode:{type:"string"},out_dir:{type:"string"}}, ["path"]),
  def("audio_compare", "analysis", {reference:{type:"string"},candidate:{type:"string"}}, ["reference","candidate"]),
  def("transaction_begin", "transaction", {label:{type:"string"}}),
  def("transaction_rollback", "transaction"),
  def("edit_subtree", "project", {path:{type:"string"},new_dsl:{type:"string"}}, ["path","new_dsl"]),
];

describe("panel system prompt", () => {
  it("discovers clip documents through revision-bound pages regardless of source size", () => {
    const projectDsl = "// private marker";
    const readers = [def("project_get", "project")];
    const prompt = buildSystemPrompt({ ...ctx, clips: true, projectDsl }, capabilities, readers);
    expect(prompt).toContain('project_get {"view":"summary"}');
    expect(prompt).toContain("expected_content_epoch");
    expect(prompt).toContain("next_offset");
    expect(prompt).not.toContain("private marker");
    expect(prompt).not.toContain("project_extract");
    expect(prompt).not.toContain("clip_operation");
    expect(prompt).not.toContain("edit_subtree");
    expect(buildSystemPrompt({ ...ctx, clips: true, projectDsl: projectDsl.repeat(90_000) }, capabilities, readers)).toBe(prompt);
  });

  it("teaches local queries and checked edits only for offered tools", () => {
    const clip = { ...ctx, clips: true, projectDsl: "// only on request" };
    const query = def("query", "project");
    const edit = def("edit", "project");
    expect(needsProjectSource([query])).toBe(false);
    const readOnly = buildSystemPrompt(clip, capabilities, [query]);
    expect(readOnly).toContain("overview for intersecting placements");
    expect(readOnly).toContain("range(start,end,overlap)");
    expect(readOnly).toContain("next_offset with the same selector and projection");
    expect(readOnly).toContain("document_start, expected_revision and expected_content_epoch");
    expect(readOnly).not.toContain("only on request");
    expect(readOnly).not.toContain("transform_notes");
    const editable = buildSystemPrompt(clip, capabilities, [query, edit]);
    expect(editable).toContain("transform_notes with scale_velocity or set_pitch");
    expect(editable).toContain("transpose, invert_pitch, velocity_ramp or reset_velocity");
    expect(readOnly).not.toContain("velocity_ramp");
    expect(editable).toContain("transform_points with set_value (matched point_id");
    expect(editable).toContain("For new keys use explicit insertion");
    expect(editable).toContain("A whole placement includes all repeats");
    expect(editable).toContain("placement(id).pass(n)");
    expect(editable).toContain("make_unique: true when authorized");
    expect(editable).toContain("dry_run: true");
  });

  it("teaches canonical Clip files without score-only reference sections", () => {
    const prompt = buildSystemPrompt({ ...ctx, clips: true }, capabilities, []);
    expect(prompt).toContain("A complete example follows.");
    expect(prompt).toContain("Declare each clip at the top level with `@clip`.");
    expect(prompt).toContain("Give every timed Clip event an explicit `@position`");
    expect(prompt).toContain("Keep step and follow shorthand out of project files.");
    expect(prompt).toContain("\n@clip line\n  - voice | preset: keys\n    @0 C4 q\n    @2 [E4 G4] h mf");
    expect(prompt).toContain("\n@track Keys\n  clip: line [1:1 - 2:1], x2");
    expect(prompt).not.toContain("## DSL Syntax Reference");
    expect(prompt).not.toContain("### Named patterns");
    expect(prompt).not.toContain("Built-in effects: eq, passive_eq");
    expect(prompt).not.toContain("Drums: kick, snare, hat_closed");
  });

  it("keeps the score target and advertises only the available project readers", () => {
    const projectDsl = "// private marker".repeat(90_000);
    const projectPath = "track:Chosen part";
    const readers = [def("project_get", "project"), def("project_search", "project"), def("project_extract", "project")];
    expect(needsProjectSource(readers)).toBe(false);
    const prompt = buildSystemPrompt({ ...ctx, projectDsl, projectPath }, capabilities, readers);
    expect(prompt).toContain('project_get {"view":"summary"}');
    expect(prompt).toContain('Current editor target: "track:Chosen part"');
    expect(prompt).toContain("with `project_extract`");
    expect(prompt).toContain("call `project_search`");
    expect(prompt).not.toContain("private marker");
    expect(prompt).not.toContain("next_offset");
    expect(prompt).not.toContain("project_dsl");
  });

  it.each(["project_extract", "project_context", "project_dsl"])("uses %s on demand without an inline source", name => {
    const offered = [def(name, "project")];
    expect(needsProjectSource(offered)).toBe(false);
    const prompt = buildSystemPrompt({ ...ctx, clips: true, projectDsl: "// only on request" }, capabilities, offered);
    expect(prompt).toContain(`\`${name}\``);
    expect(prompt).not.toContain("only on request");
    expect(prompt).not.toContain("project_get");
  });

  it.each([false, true])("bounds project excerpts when source readers are unavailable (clips=%s)", clips => {
    expect(needsProjectSource([])).toBe(true);
    const limitedTools = [def("project_search", "project")];
    expect(needsProjectSource(limitedTools)).toBe(true);
    const projectDsl = `// ${"x".repeat(7_996)}🎼 omitted tail`;
    const prompt = buildSystemPrompt({ ...ctx, clips, projectDsl }, capabilities, limitedTools);
    const excerpt = prompt.split("## Project source excerpt")[1];
    expect(excerpt).toContain("Ask for the complete target before proposing a replacement");
    expect(excerpt.match(/```ocp\n([\s\S]*?)\n```/)?.[1]).toBe(projectDsl.slice(0, 7_999));
    expect(excerpt).not.toContain("omitted tail");
    const readOnly = buildSystemPrompt({ ...ctx, clips, projectDsl: "// short source" }, capabilities, []);
    expect(readOnly).toContain("// short source");
    expect(readOnly).not.toContain("project_extract");
    expect(readOnly).not.toContain("project_get");
  });

  it("tells an audio-capable model it can hear, and says nothing about ears otherwise", () => {
    const hearing = { ...capabilities, audioIn: true };
    const heard = buildSystemPrompt(ctx, hearing, tools());
    expect(heard).toContain("## Listening");
    expect(heard).toContain("audition_range");

    // a model that cannot receive audio is not told to listen
    expect(buildSystemPrompt(ctx, capabilities, tools())).not.toContain("## Listening");
    // and the section never appears when the tool is not offered
    const withoutAudition = tools().filter((tool) => tool.name !== "audition_range");
    expect(buildSystemPrompt(ctx, hearing, withoutAudition)).not.toContain("## Listening");
  });

  it("distinguishes the Clip tool directory from a native request and the model copy from the source", () => {
    const clip = { ...ctx, clips: true };
    const hearing = { ...capabilities, audioIn: true };
    const prompt = buildSystemPrompt(clip, { ...hearing, nativeToolCalling: true }, [...tools(), def("lookup_tools", "project")]);
    expect(prompt).toContain('{"names":["edit"],"op":"transform_points.set_curve"}');
    expect(prompt).toContain("separate Undo entries");
    expect(prompt).not.toContain("transaction_commit is deferred");
    expect(prompt).toContain("inline_audio_format");
    expect(prompt).toContain("native_reference");
    expect(prompt).not.toContain("16 kHz mono");
    expect(prompt).not.toContain("render_range(path,");
    const text = buildSystemPrompt(clip, { ...hearing, nativeToolCalling: false }, tools());
    expect(text).toContain("render_range(path,");
    expect(text).not.toContain("lookup_tools");
    expect(buildSystemPrompt(clip, capabilities, [])).not.toContain("lookup_tools");
  });

  it("teaches the comma form for notes at one position", () => {
    const prompt = buildSystemPrompt(ctx, capabilities, tools());
    expect(prompt).toContain("comma list");
    expect(prompt).toContain("@0.0 G4 q mf, G5 q mf");
    expect(prompt).toContain("[D4 F4 A4] h mp");
    expect(prompt).toContain("without it the line follows the previous one");
  });

  it("summarises the advertised registry by area instead of copying schemas", () => {
    const prompt = buildSystemPrompt(ctx, capabilities, tools());
    expect(prompt).toContain("### Project");
    expect(prompt).toContain("### Range render");
    expect(prompt).toContain("### Analysis");
    expect(prompt).toContain("### Transactions");
    expect(prompt).toContain("render_range(path, start, end, stems?)");
    expect(prompt).toContain("audition_range(path?, start?, end?, tracks?)");
    expect(prompt).toContain("inline_audio_format");
    expect(prompt).toContain("analyze_notes(path, start?, end?, min_confidence?, max_notes?, tempo?, time_signature?, quantize?, project?)");
    expect(prompt).toContain("one monophonic detector");
    expect(prompt).toContain("polyphonic=true");
    expect(prompt).toContain("separate_stems(path, mode?, out_dir?)");
    expect(prompt).toContain("its `method` says which ran");
    expect(prompt).toContain("not a source separation");
    expect(prompt).toContain("audio_compare(reference, candidate)");
    expect(prompt).toContain("transaction_begin(label?)");
    expect(prompt).toContain("edit_subtree(path, new_dsl)");
    expect(prompt).toContain("expected_revision");
    expect(prompt).toContain("reuse its base revision for every edit");
    expect(prompt).toContain("saves the working file when the turn ends");
    expect(prompt).toContain("transaction_commit is deferred");
    expect(prompt).toContain("### Not available here");
    expect(prompt).toContain("edit_subtree` proposes a replacement");
    expect(prompt).not.toContain("render_offline(");
    expect(prompt).not.toContain("plugins_scan(");
  });
  it("teaches how to use available measurement evidence and recover truncated detail", () => {
    const prompt = buildSystemPrompt(ctx, capabilities, tools());
    expect(prompt).toContain("oc.audio_measurement_validity.v1");
    expect(prompt).toContain("A measured zero is valid");
    expect(prompt).toContain("support is unknown");
    expect(prompt).toContain("measurement_validity.score.value with eligible_weight / total_weight");
    expect(prompt).toContain("measurement_validity_preview. Page full details with read_toolcall when offered");
    const analyzeOnly = buildSystemPrompt(ctx, capabilities, [def("audio_analyze", "analysis")]);
    expect(analyzeOnly).toContain("oc.audio_measurement_validity.v1");
    expect(analyzeOnly).not.toContain("measurement_validity.score.value");
    expect(analyzeOnly).toContain("read_toolcall when offered");
    expect(buildSystemPrompt(ctx, capabilities, [def("analyze_notes", "analysis")])).not.toContain("measurement_validity");
  });

  it("states the approval rule only when a destructive tool is offered", () => {
    const deleting = [...tools(), {...def("tracks_remove", "tracks", {index:{type:"integer"}}, ["index"]), approval:"confirm" as const}];
    const prompt = buildSystemPrompt(ctx, capabilities, deleting);
    expect(prompt).toContain("## Destructive calls");
    expect(prompt).toContain("`tracks_remove`");
    expect(prompt).toContain("A person approves one before it runs");
    expect(prompt).toContain("a session with nobody to ask refuses it");

    // A surface without a destructive tool has nothing to warn about.
    expect(buildSystemPrompt(ctx, capabilities, tools())).not.toContain("## Destructive calls");
  });

  it("teaches asking, searching and host notices only where they apply", () => {
    const prompt = buildSystemPrompt(ctx, capabilities, panelTools());
    expect(prompt).toContain("## Asking the user");
    expect(prompt).toContain("ask_user");
    expect(prompt).toContain("answered: false");
    expect(prompt).toContain("## Searching names");
    expect(prompt).toContain("project_search");
    expect(prompt).toContain("sections");
    expect(prompt).toContain("## Host notices");
    expect(prompt).toContain("project_bound");
    expect(prompt).toContain("outside_changes");
    expect(prompt).toContain("tool_surface");
    expect(prompt).toContain("round_budget");

    // A surface without those tools does not advertise them.
    const bare = buildSystemPrompt(ctx, capabilities, tools());
    expect(bare).not.toContain("## Asking the user");
    expect(bare).not.toContain("## Searching names");
    // Host notice semantics still matter without either tool.
    expect(bare).toContain("## Host notices");
  });

  it("switches the tool-call format with native tool support", () => {
    expect(buildSystemPrompt(ctx, capabilities, tools())).toContain("native function tools");
    const text = buildSystemPrompt(ctx, {...capabilities, nativeToolCalling:false}, tools());
    expect(text).toContain('{"tool":"NAME","args":{...}}');
  });

  const skillTools = (): ToolDef[] => [
    def("list_skills", "skills"),
    def("read_skill", "skills", {id:{type:"string"}}, ["id"]),
    ...tools(),
  ];
  const skillIndex: SkillRef[] = [
    {id:"dsl-subtree-paths", title:"DSL subtree paths", category:"editing"},
    {id:"writing-notes", title:"Writing notes and phrases", category:"editing"},
  ];

  it("includes the skill index only when the skill tools are offered", () => {
    const offered = buildSystemPrompt(ctx, capabilities, skillTools(), skillIndex);
    expect(offered).toContain("## Skills");
    expect(offered).toContain("dsl-subtree-paths");
    expect(offered).toContain("guess at DSL syntax");
    expect(offered).toContain("do not recognise");
    // One sentence: a refusal may name a skill, and reading it is the retry.
    expect(offered).toContain("A refused tool call may carry a `skill` id; read that skill before retrying.");

    const absent = buildSystemPrompt(ctx, capabilities, tools());
    expect(absent).not.toContain("## Skills");
    expect(absent).not.toContain("list_skills");
    expect(absent).not.toContain("may carry a `skill` id");

    // Half the pair is not enough to act on the index.
    const half = buildSystemPrompt(ctx, capabilities, [def("list_skills", "skills")]);
    expect(half).not.toContain("## Skills");
  });

  it("orders tool docs before the skill index and project inspection last", () => {
    const prompt = buildSystemPrompt(ctx, capabilities, skillTools(), skillIndex);
    const toolDocs = prompt.indexOf("### Project");
    const skills = prompt.indexOf("## Skills");
    const inspection = prompt.indexOf("## Project inspection");
    expect(toolDocs).toBeGreaterThan(-1);
    expect(skills).toBeGreaterThan(toolDocs);
    expect(inspection).toBeGreaterThan(skills);
    expect(prompt).not.toContain("## Project source");
  });

  it("never carries a skill body into the prompt", () => {
    const withBodies = [{...skillIndex[0], body:"SECRET-SKILL-BODY"}] as unknown as SkillRef[];
    const prompt = buildSystemPrompt(ctx, capabilities, skillTools(), withBodies);
    expect(prompt).not.toContain("SECRET-SKILL-BODY");
  });

  /** A note at the store's cap, spread over `lines` roughly equal lines. */
  const maxNote = (lines = 1): string => {
    const width = Math.floor((PROJECT_NOTE_MAX_CHARS - (lines - 1)) / lines);
    return Array.from({ length: lines }, (_, index) =>
      (`Stem ${index + 1} prints at -14 LUFS. `).padEnd(width, "x").slice(0, width)).join("\n");
  };

  it("carries this project's note once, and never another project's", () => {
    const a = { ...ctx, projectNote: "Always print stems at -14 LUFS." };
    const b = { ...ctx, projectNote: "This song is in D minor; do not modulate." };
    const promptA = buildSystemPrompt(a, capabilities, panelTools(), skillIndex);
    const promptB = buildSystemPrompt(b, capabilities, panelTools(), skillIndex);
    // Exactly once: the note is data, so no other section repeats it.
    expect(promptA.split("Always print stems at -14 LUFS.").length - 1).toBe(1);
    expect(promptA).not.toContain("do not modulate");
    expect(promptB.split("This song is in D minor; do not modulate.").length - 1).toBe(1);
    expect(promptB).not.toContain("-14 LUFS");
    // Placement: after the base prompt, before the first tool material.
    const heading = promptA.indexOf("## Project instructions");
    expect(heading).toBeGreaterThan(promptA.indexOf("## Behavior rules"));
    expect(heading).toBeLessThan(promptA.indexOf("## Available tools"));
  });

  it("adds nothing at all when the project has no note", () => {
    const bare = buildSystemPrompt(ctx, capabilities, panelTools(), skillIndex);
    expect(bare).not.toContain("## Project instructions");
    for (const projectNote of ["", "   ", "\n\t \n", undefined]) {
      expect(buildSystemPrompt({ ...ctx, projectNote }, capabilities, panelTools(), skillIndex)).toBe(bare);
    }
  });

  const panelTools = (): ToolDef[] => [
    ...skillTools(),
    def("presets_list", "presets"),
    def("presets_set_params", "presets", {name:{type:"string"},params:{type:"object"}}, ["name","params"]),
    def("presets_set_param", "presets", {name:{type:"string"},param:{type:"string"},value:{type:"string"}}, ["name","param"]),
    def("devices_catalog", "devices"),
    def("plugins_programs", "plugin", {preset:{type:"string"}}, ["preset"]),
    def("plugins_select_program", "plugin", {preset:{type:"string"},index:{type:"integer"}}, ["preset"]),
    def("content_libraries", "plugin"),
    def("content_library_register", "plugin", {path:{type:"string"}}, ["path"]),
    def("project_search", "project", {query:{type:"string"},kinds:{type:"array"},limit:{type:"integer"}}, ["query"]),
    def("ask_user", "project", {question:{type:"string"},options:{type:"array"},free_text:{type:"boolean"}}, ["question"]),
    def("plan_update", "sessions", {goal:{type:["string","null"]},items:{type:"array"}}),
  ];

  it("teaches the capabilities the DSL supports beyond the basic reference", () => {
    const prompt = buildSystemPrompt(ctx, capabilities, panelTools());
    for (const section of [
      "### Automation lanes",
      "### Sections and repeat",
      "### Drum kits (@kit)",
      "### Placed audio (@audio_clip)",
    ]) {
      expect(prompt, section).toContain(section);
    }
    // automation: two targets, two points, a curve and the lane attributes.
    // A control lane is a step list, so `curve=`/`tension=` belong to the
    // effect-parameter lane only.
    expect(prompt).toContain("automation: brightness {1:1=20%, 5:1=90%}");
    expect(prompt).toContain("automation: eq.high_gain [ppq=480] smoothing=25ms");
    // a section repeat and the kit/audio-clip forms the prompt never taught
    expect(prompt).toContain("repeat: 2");
    // the section reference names the tools that write a repeat, not just the syntax
    expect(prompt).toContain("sections_list");
    expect(prompt).toContain("sections_add");
    expect(prompt).toContain("sections_remove");
    expect(prompt).toContain("@kit basic");
    expect(prompt).toContain("pad kick  | note: C2");
    expect(prompt).toContain("@audio_clip intro [1:1 - 5:1] | track: tape");
    expect(prompt).toContain('file: "media/intro.flac"');
  });

  it("keeps every reference section the prompt already taught", () => {
    const prompt = buildSystemPrompt(ctx, capabilities, tools());
    for (const title of [
      "Project header (tempo and meter changes)",
      "Presets (sound sources)",
      "Named patterns (reusable content)",
      "Track with effects, mix and a clip",
      "Inline phrases (notes directly in tracks)",
      "Several notes at once (one position, comma list)",
      "Drum notation",
      "Buses (shared routing)",
      "Master",
      "Sections and repeat",
      "Sustain pedal",
    ]) {
      expect(prompt, title).toContain(`### ${title}`);
    }
    for (const prose of ["### Pitch:", "### Duration", "### Dynamics", "### Articulations", "### Key rules"]) {
      expect(prompt, prose).toContain(prose);
    }
    // the core note forms render verbatim
    expect(prompt).toContain("@0.0 G4 q mf, G5 q mf");
    expect(prompt).toContain("@0 pedal down");
    expect(prompt).toContain("@2.0 pedal down");
    expect(prompt).toContain("[D4 F4 A4] h mp");
    expect(prompt).toContain("mix: | vol: -3dB, pan: 0, send(reverb: 30%), send(delay: 15%)");
    expect(prompt).toContain("Built-in effects: eq, passive_eq");
    expect(prompt).toContain("Drums: kick, snare, hat_closed");
    expect(prompt).toContain("Drums: kick, snare, hat_closed, hat_open, tom, clap, rim.");
  });

  it("tells the model to read names before setting them", () => {
    const prompt = buildSystemPrompt(ctx, capabilities, panelTools());
    expect(prompt).toContain("## Finding names");
    expect(prompt).toContain("presets_list");
    expect(prompt).toContain("devices_catalog");
    expect(prompt).toContain("presets_set_params");
    expect(prompt).toContain("plugins_programs");
    expect(prompt).toContain("content_library_register");
    // names the panel cannot enumerate are not advertised
    expect(buildSystemPrompt(ctx, capabilities, tools())).not.toContain("## Finding names");
  });

  it("states the working loop only when there is a way to check the result", () => {
    const prompt = buildSystemPrompt(ctx, capabilities, panelTools());
    expect(prompt).toContain("## How to work");
    expect(prompt).toContain("before editing");
    const noMeasure = tools().filter((tool) => !["render_range", "audio_analyze", "audition_range"].includes(tool.name));
    expect(buildSystemPrompt(ctx, capabilities, noMeasure)).not.toContain("## How to work");
  });

  it("keeps the whole prompt within its line and token budget", () => {
    const prompt = buildSystemPrompt(ctx, {...capabilities, audioIn: true}, panelTools(), skillIndex);
    const lines = prompt.split("\n").length;
    const tokens = Math.ceil(prompt.length / 4);
    // 2026-11-16: 284 lines / 3592 chars-4 tokens after the search, asking
    // and host-notice sections joined the base prompt (291 / 3673 with a
    // destructive tool present). Earlier: 250 lines / 2935 chars-4 tokens
    // after the reference became
    // parsed data (219 / 2210 before) and six producer tools joined the panel
    // surface. Tool docs are generated from the registry, so their signatures
    // are the cost of advertising them; the ceiling moved with the surface
    // (2800 -> 2900 -> 3000) rather than trimming teaching text. Today it sits at
    // 2935: plugin state tools, the beat-grid note, the producer tools and the
    // section reference. The sustain-pedal reference cost a section and a key
    // rule (3069 / 262 lines), so the ceiling moved with it. The glissando
    // reference costs one section (3193 / 271 lines). `swing:` and
    // `gain_automation:` were missing from the reference entirely, and the
    // former cost a measured session five rounds, so they are taught here
    // too. The hairpin section is one line plus the notes it spans. The
    // approval paragraph plus the tool doc that advertises a removal costs a
    // section, so the ceiling is measured with a destructive tool present. The
    // surface carries the panel-local tools too, so their gated sections
    // (asking the user, planning) count against the budget.
    expect(lines, `${lines} lines`).toBeLessThanOrEqual(300);
    expect(tokens, `${tokens} chars/4`).toBeLessThanOrEqual(3828);
    // Worst case: a surface that also offers a destructive tool pays for the
    // approval section, so the budget is measured with it present.
    const deleting = [...panelTools(), {...def("tracks_remove", "tracks", {index:{type:"integer"}}, ["index"]), approval:"confirm" as const}];
    const withApproval = buildSystemPrompt(ctx, {...capabilities, audioIn: true}, deleting, skillIndex);
    expect(withApproval).toContain("## Planning");
    expect(withApproval).toContain("## Asking the user");
    expect(withApproval.split("\n").length, `${withApproval.split("\n").length} lines with approval`).toBeLessThanOrEqual(300);
    expect(Math.ceil(withApproval.length / 4), `${Math.ceil(withApproval.length / 4)} chars/4 with approval`).toBeLessThanOrEqual(3828);
    // The project note is counted against the same budget. A note at the
    // store's cap costs its own share, PROJECT_NOTE_TOKEN_BUDGET, plus the
    // heading and the one sentence that introduces it: measured 300 lines /
    // 3828 tokens without a note, 325 lines / 4867 tokens with a full 20-line
    // note. The ceilings below are the base budget plus that share.
    const note = maxNote(20);
    expect(note.length).toBeLessThanOrEqual(PROJECT_NOTE_MAX_CHARS);
    expect(noteTokens(note)).toBeLessThanOrEqual(PROJECT_NOTE_TOKEN_BUDGET);
    const withNote = buildSystemPrompt(
      {...ctx, projectNote: note}, {...capabilities, audioIn: true}, deleting, skillIndex,
    );
    const noteLines = withNote.split("\n").length;
    const noteTokensUsed = Math.ceil(withNote.length / 4);
    expect(noteLines, `${noteLines} lines with a full note`).toBeLessThanOrEqual(300 + 20 + 8);
    expect(noteTokensUsed, `${noteTokensUsed} chars/4 with a full note`)
      .toBeLessThanOrEqual(3828 + PROJECT_NOTE_TOKEN_BUDGET + 60);
  });
});
