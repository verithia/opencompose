const test = require("node:test");
const assert = require("node:assert/strict");
const grammar = require("../syntaxes/ocp.tmLanguage.json");

test("the grammar highlights clip vocabulary and canonical positions", () => {
  const pattern = (group) => new RegExp(grammar.repository[group].match);
  for (const token of ["@clip", "@kit", "@group", "@control_link"]) {
    assert.match(token, pattern("keywords"));
  }
  for (const token of ["@pattern", "@phrase", "@vocal_tune", "@audio_clip"]) {
    assert.doesNotMatch(token, pattern("keywords"));
  }
  for (const key of ["rate:", "period:", "retrigger:", "ch:", "routes:", "loop:"]) {
    assert.match(key, pattern("properties"));
  }
  for (const key of ["instrument:", "playlist_lane:", "repeat:", "solo:"]) {
    assert.doesNotMatch(key, pattern("properties"));
  }
  for (const token of ["3*8th", "q3:2", "32nd", "w/3", "q.."]) {
    assert.equal(token.match(pattern("durations"))[0], token);
  }
  assert.match("cc64 127", pattern("controllers"));
  const position = grammar.repository.numbers.patterns.find((p) => p.name === "constant.numeric.position.ocp");
  assert.equal("17:1:3".match(new RegExp(position.match))[0], "17:1");
});
