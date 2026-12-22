import { expect, test } from "bun:test";
import { AppCredentials } from "../src/credentials.ts";

const token = (access: string, expires: number) => ({ provider: "openai-codex", access, expires });

test("an expiring token is asked of the app, once", async () => {
  const asked: string[] = [];
  const credentials = new AppCredentials((provider) => asked.push(provider));
  credentials.give(token("old", Date.now() + 1000));
  const both = [credentials.modify("openai-codex"), credentials.modify("openai-codex")];
  await Promise.resolve();
  expect(asked).toEqual(["openai-codex"]);
  credentials.give(token("new", Date.now() + 3_600_000));
  for (const got of await Promise.all(both)) expect(got).toMatchObject({ access: "new", refresh: "" });
  expect(await credentials.modify("openai-codex")).toMatchObject({ access: "new" });
  expect(asked).toHaveLength(1);
});
