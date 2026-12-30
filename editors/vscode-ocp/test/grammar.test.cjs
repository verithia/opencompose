const test = require("node:test");
const assert = require("node:assert/strict");
const configuration = require("../language-configuration.json");
const grammar = require("../syntaxes/ocp.tmLanguage.json");

test("the grammar highlights clip vocabulary and canonical positions", () => {
  const pattern = (group) => new RegExp(grammar.repository[group].match);
  for (const token of ["@clip", "@kit", "@group", "@control_link"]) {
    assert.match(token, pattern("keywords"));
  }
  for (const token of ["@pattern", "@phrase", "@vocal_tune", "@audio_clip", "  @clip groove [1:1 - 2:1]"]) {
    assert.doesNotMatch(token, pattern("keywords"));
  }
  for (const key of ["rate:", "period:", "retrigger:", "ch:", "routes:", "loop:", "clip:"]) {
    assert.match(key, pattern("properties"));
  }
  for (const key of ["instrument:", "playlist_lane:", "repeat:", "solo:", "step:"]) {
    assert.doesNotMatch(key, pattern("properties"));
  }
  for (const token of ["3*8th", "q3:2", "32nd", "w/3", "q.."]) {
    assert.equal(token.match(pattern("durations"))[0], token);
  }
  assert.match("@0 cc64 127", pattern("controllers"));
  assert.doesNotMatch("follow", pattern("modifiers"));
  const position = grammar.repository.numbers.patterns.find((p) => p.name === "constant.numeric.position.ocp");
  assert.equal("17:1:3".match(new RegExp(position.match))[0], "17:1");
});

test("top-level clips fold and indent without treating event anchors as declarations", () => {
  for (const marker of Object.values(configuration.folding.markers)) {
    assert.match("@clip groove", new RegExp(marker));
    assert.doesNotMatch("    @0 C4 q", new RegExp(marker));
  }
  assert.match("@clip groove", new RegExp(configuration.indentationRules.increaseIndentPattern));
  assert.doesNotMatch("    @0 C4 q", new RegExp(configuration.indentationRules.decreaseIndentPattern));
});
