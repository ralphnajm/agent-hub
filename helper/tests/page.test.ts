// `read_page`: what it refuses, and the built executable reading from a server
// on this machine that stands in for the made-up host `pages.test`.
import { afterAll, expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { gzipSync } from "node:zlib";
import { addresses, checked, isPublic, type Page } from "../src/page.ts";
import { CHUNK, part } from "../src/web.ts";
import { folder, HELPER, open, Turn } from "./helper.ts";

/** A PDF with a page for each of `pages`, each a line of text. */
function pdf(pages: string[]): Uint8Array {
  const kids = pages.map((_, at) => `${4 + at * 2} 0 R`).join(" ");
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    `<< /Type /Pages /Kids [${kids}] /Count ${pages.length} >>`,
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ...pages.flatMap((text, at) => {
      const stream = `BT /F1 12 Tf 20 100 Td (${text}) Tj ET`;
      return [
        `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 3 0 R >> >> /Contents ${5 + at * 2} 0 R >>`,
        `<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`,
      ];
    }),
  ];
  let file = "%PDF-1.4\n";
  const offsets = objects.map((object, at) => {
    const offset = file.length;
    file += `${at + 1} 0 obj\n${object}\nendobj\n`;
    return offset;
  });
  const xref = file.length;
  const rows = offsets.map((offset) => `${String(offset).padStart(10, "0")} 00000 n \n`).join("");
  file += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n${rows}trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF`;
  return new TextEncoder().encode(file);
}

const HTML = `<!doctype html><html><head><title>Release &amp; notes</title><style>p{}</style></head><body>
<h1>Notes</h1><p>Read the <a href="/guide">guide</a>, <a href="#top">above</a>.</p><script>secret()</script>
<img src="x.png" alt="A chart"></body></html>`;

/** A response that never ends, `chunk` every `ms`. */
function endless(chunk: Uint8Array, ms: number) {
  let timer: ReturnType<typeof setInterval>;
  return new Response(
    new ReadableStream({
      start: (out) => void (timer = setInterval(() => out.enqueue(chunk), ms)),
      cancel: () => clearInterval(timer),
    }),
    { headers: { "content-type": "text/plain" } },
  );
}

const to = (location: string) => new Response(null, { status: 302, headers: { location } });
const typed = (body: string | Uint8Array, type: string, more: Record<string, string> = {}) =>
  new Response(body as BodyInit, { headers: { "content-type": type, ...more } });

const server = Bun.serve({
  port: 0,
  hostname: "127.0.0.1",
  idleTimeout: 60,
  fetch(request) {
    const { pathname } = new URL(request.url);
    const hop = /^\/hop\/(\d+)$/.exec(pathname)?.[1];
    if (hop) return to(Number(hop) > 0 ? `/hop/${Number(hop) - 1}` : "/page");
    switch (pathname) {
      case "/page":
        return typed(HTML, "text/html; charset=utf-8");
      case "/packed":
        return typed(gzipSync("unpacked text"), "text/plain", { "content-encoding": "gzip" });
      case "/latin":
        return typed(new Uint8Array([99, 97, 102, 233]), "text/plain; charset=iso-8859-1");
      case "/json":
        return typed('{"a":1}', "application/ld+json");
      case "/long":
        return typed(`${"x".repeat(CHUNK - 1)}😀${"y".repeat(CHUNK)}`, "text/plain");
      case "/paper.pdf":
        return typed(pdf(["First page", "Second page"]), "application/pdf");
      case "/broken.pdf":
        return typed("%PDF-1.4\nnot really", "application/pdf");
      case "/image":
        return typed(new Uint8Array([137, 80, 78, 71, 0]), "image/png");
      case "/app":
        return typed("<!doctype html><title>App</title><div id=root></div><script src=a.js></script>", "text/html");
      case "/private":
        return new Response("no", { status: 403 });
      case "/away":
        return to("http://127.0.0.1:1/secrets");
      case "/away-name":
        return to("http://localhost:1/secrets");
      case "/flood":
        return endless(new Uint8Array(1024 * 1024).fill(97), 1);
      case "/trickle":
        return endless(new Uint8Array([97]), 200);
      case "/bomb":
        return typed(gzipSync(new Uint8Array(50 * 1024 * 1024)), "text/plain", { "content-encoding": "gzip" });
      case "/nested":
        return typed("<div>".repeat(200_000), "text/html");
      default:
        return new Response("gone", { status: 404 });
    }
  },
});
afterAll(() => void server.stop(true));

const env = { AGENT_HUB_PAGE_HOST: `pages.test=127.0.0.1:${server.port}` };

/** The reader as a turn starts it. */
async function read(url: string): Promise<Page & { error?: string }> {
  const child = Bun.spawn([HELPER, "--read-page"], { env, stdin: new Blob([JSON.stringify({ url })]), stdout: "pipe" });
  return JSON.parse(await new Response(child.stdout).text());
}
const at = (path: string) => read(`http://pages.test${path}`);

test("only addresses of the public internet are public", () => {
  for (const address of ["93.184.216.34", "1.1.1.1", "2606:4700::1111", "::ffff:8.8.8.8"]) {
    expect([address, isPublic(address)]).toEqual([address, true]);
  }
  const refused = [
    ["127.0.0.1", "127.255.0.1", "0.0.0.0", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254"],
    ["100.64.0.1", "192.0.0.1", "198.18.0.1", "224.0.0.1", "255.255.255.255", "240.0.0.1"],
    ["::", "::1", "fe80::1", "fe80::1%eth0", "fc00::1", "fd12::1", "fec0::1", "ff02::1", "2001:db8::1"],
    // IPv4 inside IPv6.
    ["::ffff:127.0.0.1", "::ffff:192.168.0.1", "::127.0.0.1", "64:ff9b::7f00:1", "2002:7f00:1::", "2001::1"],
    ["not an address", ""],
  ].flat();
  for (const address of refused) expect([address, isPublic(address)]).toEqual([address, false]);
});

test("a bare address is refused in every notation, and so is anything but plain http and https", () => {
  for (const host of ["127.0.0.1", "0x7f.1", "2130706433", "017700000001", "127.1", "0", "[::1]", "[::ffff:127.0.0.1]"]) {
    expect(() => checked(`http://${host}:8080/`)).toThrow("is a private address");
  }
  for (const url of ["file:///etc/passwd", "ftp://example.com/", "data:text/plain,hi"]) {
    expect(() => checked(url)).toThrow("http and https only");
  }
  expect(() => checked("https://user:pass@example.com/")).toThrow("user name or password");
  expect(() => checked("example.com")).toThrow("full web address");
  expect(checked("https://example.com/a?b#c").href).toBe("https://example.com/a?b#c");
});

test("a name is refused when any of its addresses is private", async () => {
  const resolved = (...found: string[]) => () => Promise.resolve(found.map((address) => ({ address, family: 4 })));
  expect(await addresses("a", resolved("93.184.216.34"))).toHaveLength(1);
  await expect(addresses("a", resolved("93.184.216.34", "10.0.0.1"))).rejects.toThrow("a is a private address");
  await expect(addresses("a", resolved())).rejects.toThrow("no address");
  await expect(addresses("localhost")).rejects.toThrow("private address");
  expect((await read("http://localhost:1/")).error).toContain("localhost is a private address");
});

test("a page is its title and its text as Markdown, with whole links", async () => {
  const page = await at("/page#part");
  expect(page).toEqual({
    url: "http://pages.test/page",
    title: "Release & notes",
    text: "# Notes\n\nRead the [guide](http://pages.test/guide), above.\n\n A chart",
  });
  expect((await at("/packed")).text).toBe("unpacked text");
  expect((await at("/latin")).text).toBe("café");
  expect((await at("/json")).text).toBe('{"a":1}');
  expect((await at("/paper.pdf")).text).toBe("[Page 1 of 2]\nFirst page\n\n[Page 2 of 2]\nSecond page");
  expect((await at("/app")).note).toContain("may need JavaScript");
});

test("what can't be read says why", async () => {
  expect((await at("/image")).error).toBe("read_page reads web pages, text and PDFs, not image/png");
  expect((await at("/broken.pdf")).error).toStartWith("The PDF couldn't be read");
  expect((await at("/private")).error).toContain("403. It may need a sign-in");
  expect((await at("/nothing")).error).toBe("The page answered 404");
});

test("redirects are followed five times, each checked", async () => {
  expect((await at("/hop/4")).url).toBe("http://pages.test/page");
  expect((await at("/hop/5")).error).toContain("more than 5 times");
  expect((await at("/away")).error).toContain("127.0.0.1 is a private address");
  expect((await at("/away-name")).error).toContain("localhost is a private address");
});

test("a page too large or too slow is left", async () => {
  expect((await at("/flood")).error).toBe("The page is larger than 10 MB");
  expect((await at("/bomb")).error).toBe("The page is larger than 10 MB");
  expect((await at("/trickle")).error).toBe("The page took longer than 20 s to download");
}, 60_000);

test("the parts of a long page join up, where it came from first", () => {
  const text = `${"x".repeat(CHUNK - 1)}😀${"y".repeat(CHUNK)}`;
  const page = { url: "https://example.com/", title: "Long", text };
  const inside = (said: string) => /<web-content id="\w+">\n(?:Title: Long\n\n)?([\s\S]*)\n<\/web-content/.exec(said)![1]!;
  let joined = "";
  for (let offset: number | undefined = 0; offset !== undefined; ) {
    const said = part(page, offset);
    expect(said).toStartWith("Source: https://example.com/\nCharacters ");
    joined += inside(said);
    const next = /Read on with offset (\d+)/.exec(said)?.[1];
    offset = next === undefined ? undefined : Number(next);
  }
  expect(joined).toBe(text);
  expect(part({ url: "https://a.test/", text: "short" }, 0)).toStartWith("Source: https://a.test/\n\nWeb content follows");
});

/** The processes reading a page that `parent` started. */
function readers(parent: number): number[] {
  return readdirSync("/proc").flatMap((entry) => {
    try {
      const stat = readFileSync(`/proc/${entry}/stat`, "utf8");
      const ppid = Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[1]);
      return ppid === parent && readFileSync(`/proc/${entry}/cmdline`, "utf8").includes("--read-page") ? [Number(entry)] : [];
    } catch {
      return [];
    }
  });
}

const call = (url: string) => `call read_page ${JSON.stringify({ url })}`;

test("a turn reads a page, as it reads its other tools' results", async () => {
  using dir = folder();
  const turn = new Turn(dir.path, env);
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: call("http://pages.test/page") });
  await turn.until("settled");
  const [end] = turn.all("tool_end");
  expect(end!.isError).toBe(false);
  expect(end!.output).toStartWith("Source: http://pages.test/page\n\n");
  expect(end!.output).toContain("Title: Release & notes\n\n# Notes");
});

test("a page that can't be turned into text is stopped", async () => {
  using dir = folder();
  const turn = new Turn(dir.path, env);
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: call("http://pages.test/nested") });
  await turn.until("settled");
  expect(turn.all("tool_end")[0]!.isError).toBe(true);
  expect((await turn.ended()).code).toBe(0);
}, 60_000);

test.if(process.platform === "linux")("the reader has no token, and ends with a stopped turn", async () => {
  using dir = folder();
  const turn = new Turn(dir.path, { ...env, SECRET_OF_THE_SHELL: "s" });
  turn.send(open(dir.path));
  turn.send({ type: "prompt", text: call("http://pages.test/trickle") });
  await turn.until("tool_start");
  let child: number | undefined;
  while (!(child = readers(turn.pid)[0])) await Bun.sleep(20);
  const given = readFileSync(`/proc/${child}/environ`, "utf8").split("\0").filter(Boolean);
  expect(given).toEqual([`AGENT_HUB_PAGE_HOST=${env.AGENT_HUB_PAGE_HOST}`]);
  turn.send({ type: "abort" });
  await turn.until("settled");
  await turn.ended();
  expect(readdirSync("/proc")).not.toContain(String(child));
});
