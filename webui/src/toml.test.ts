import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { test } from "node:test";

import { format } from "./toml.ts";

test("format leaves what bot init writes as it is: the config, and the config with each agent's table", () => {
  const dir = new URL("../../crates/daemon/templates/", import.meta.url);
  const config = readFileSync(new URL("config.toml", dir), "utf8");
  const agents = readdirSync(new URL("agents/", dir)).map((name) => readFileSync(new URL(`agents/${name}`, dir), "utf8"));
  assert.equal(agents.length, 5);
  for (const written of [config, ...agents.map((agent) => config + agent)]) assert.equal(format(written), written);
});

test("format changes only white space, and none inside a string", () => {
  const before = [
    "",
    "[hub]   ",
    'listen = "127.0.0.1:7878" # loopback',
    "",
    "",
    "",
    "origins = [] #   browser origins\t",
    'env = { OPENAI_API_KEY = "env:OPENAI_API_KEY" } # or CODEX_API_KEY',
    'name = "a # not a comment, \\" nor this #"   ',
    "path = 'C:\\# not one either'\t# one",
    "  # a comment of its own   ",
    'rule = """',
    "keeps   ",
    "",
    "",
    '# and this, \\""" inside the string',
    '""" # after it',
    "lit = '''",
    "  stays as written  ",
    "'''",
    "",
    "",
  ].join("\n");
  const after = [
    "[hub]",
    'listen = "127.0.0.1:7878"           # loopback',
    "",
    "origins = []                        #   browser origins",
    'env = { OPENAI_API_KEY = "env:OPENAI_API_KEY" }  # or CODEX_API_KEY',
    'name = "a # not a comment, \\" nor this #"',
    "path = 'C:\\# not one either'        # one",
    "  # a comment of its own",
    'rule = """',
    "keeps   ",
    "",
    "",
    '# and this, \\""" inside the string',
    '""" # after it',
    "lit = '''",
    "  stays as written  ",
    "'''",
    "",
  ].join("\n");
  assert.equal(format(before), after);
  assert.equal(format(after), after);
});

test("format ends a multi-line string at the last three quotes of the run that closes it", () => {
  // Its words may end in one or two of its own quotes, and a string that opens after it on the line is one still.
  const text = ['pair = ["""say "hi"""", """', "  stays  ", "", "", '"""]', ""].join("\n");
  assert.equal(format(text), text);
});
