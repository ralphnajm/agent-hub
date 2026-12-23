// Reads one web page for `read_page`, in a process of its own
// (`--read-page`): converting what a site sends can take forever, so the
// caller kills it at the time limit. It gets no token and hardly any
// environment, keeps no cookies and writes nothing.
import { lookup as resolve } from "node:dns";
import http, { type IncomingMessage, type RequestOptions } from "node:http";
import https from "node:https";
import type { Readable } from "node:stream";
import { createBrotliDecompress, createGunzip, createInflate } from "node:zlib";
import ipaddr from "ipaddr.js";
import TurndownService from "turndown";

/** Counted after decompression. */
const MAX_BYTES = 10 * 1024 * 1024;
const DOWNLOAD_MS = 20_000;
const REDIRECTS = 5;
/** The checks' stand-in: one made-up `.test` host served on this machine, as `name.test=127.0.0.1:port`. */
export const PAGE_HOST = "AGENT_HUB_PAGE_HOST";

export interface Page {
  /** Where the redirects ended. */
  url: string;
  title?: string;
  text: string;
  /** What the reader should know of the text, such as that there's none. */
  note?: string;
}

/** Whether `address` is one of the public internet's: not this machine's, the local network's or a reserved one. */
export function isPublic(address: string): boolean {
  if (address.includes("%") || !ipaddr.isValid(address)) return false;
  let ip = ipaddr.parse(address);
  if (ip.kind() === "ipv6") {
    const six = ip as ipaddr.IPv6;
    // Only global unicast, which leaves out the older ways of writing an IPv4 address in one.
    if (!six.isIPv4MappedAddress()) return six.range() === "unicast" && (six.parts[0]! & 0xe000) === 0x2000;
    ip = six.toIPv4Address();
  }
  return ip.range() === "unicast";
}

type Address = { address: string; family: number };
export type Resolver = (host: string) => Promise<Address[]>;

const system: Resolver = (host) =>
  new Promise((done, failed) =>
    resolve(host, { all: true }, (error, addresses) => (error ? failed(error) : done(addresses))),
  );

const PRIVATE = "read_page reads public addresses only, not ones on this machine or the local network";

/** The addresses of `host`, when every one of them is public. */
export async function addresses(host: string, resolver: Resolver = system): Promise<Address[]> {
  const found = await resolver(host).catch(() => []);
  if (found.length === 0) throw new Error(`There's no address for ${host}`);
  if (!found.every(({ address }) => isPublic(address))) throw new Error(`${host} is a private address. ${PRIVATE}`);
  return found;
}

function standIn(env: Record<string, string | undefined>) {
  const [, host, port] = /^([\w.-]+\.test)=127\.0\.0\.1:(\d+)$/.exec(env[PAGE_HOST] ?? "") ?? [];
  return host ? { host, port: Number(port) } : undefined;
}

/** `text` as an address this reads, or why not. A name's addresses are checked as it's connected to. */
export function checked(text: string): URL {
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    throw new Error("That isn't a full web address, such as https://example.com/page");
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") throw new Error("read_page reads http and https only");
  if (url.username || url.password) throw new Error("read_page takes no address with a user name or password");
  // A bare address is connected to without a lookup, so it's checked here.
  const host = url.hostname.replace(/^\[|\]$/g, "");
  if (ipaddr.isValid(host) && !isPublic(host)) throw new Error(`${host} is a private address. ${PRIVATE}`);
  return url;
}

function request(url: URL, signal: AbortSignal): Promise<IncomingMessage> {
  const stand = standIn(process.env);
  const standing = stand?.host === url.hostname ? stand : undefined;
  const options: RequestOptions = {
    agent: false,
    signal,
    headers: {
      "user-agent": "AgentHub/1.0 (read_page)",
      accept: "text/html, text/markdown, text/plain, application/json, application/pdf, */*;q=0.5",
      "accept-encoding": "gzip, deflate, br",
    },
    lookup: (host, asked, done) => {
      const found = standing ? Promise.resolve([{ address: "127.0.0.1", family: 4 }]) : addresses(host);
      found.then(
        (list) => (asked.all ? (done as (e: null, a: Address[]) => void)(null, list) : done(null, list[0]!.address, list[0]!.family)),
        (error) => done(error, "", 4),
      );
    },
    ...(standing ? { port: standing.port } : {}),
  };
  return new Promise((answered, failed) => {
    const sent = (url.protocol === "https:" ? https : http).request(url, options, answered);
    sent.on("error", failed);
    sent.end();
  });
}

async function body(response: IncomingMessage): Promise<Buffer> {
  const encoding = response.headers["content-encoding"]?.toLowerCase().trim();
  const unpack =
    encoding === "gzip" || encoding === "x-gzip"
      ? createGunzip()
      : encoding === "deflate"
        ? createInflate()
        : encoding === "br"
          ? createBrotliDecompress()
          : undefined;
  if (encoding && encoding !== "identity" && !unpack) throw new Error(`The page is packed as ${encoding.slice(0, 40)}, which read_page can't open`);
  let stream: Readable = response;
  if (unpack) {
    response.on("error", (error) => unpack.destroy(error));
    stream = response.pipe(unpack);
  }
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of stream) {
    size += (chunk as Buffer).length;
    if (size > MAX_BYTES) throw new Error("The page is larger than 10 MB");
    chunks.push(chunk as Buffer);
  }
  return Buffer.concat(chunks);
}

async function download(text: string) {
  const signal = AbortSignal.timeout(DOWNLOAD_MS);
  let url = checked(text);
  try {
    for (let redirects = 0; ; redirects++) {
      const response = await request(url, signal);
      const status = response.statusCode ?? 0;
      const location = response.headers.location;
      if ([301, 302, 303, 307, 308].includes(status) && location) {
        response.destroy();
        if (redirects === REDIRECTS) throw new Error(`The page redirects more than ${REDIRECTS} times`);
        url = checked(new URL(location, url).href);
        continue;
      }
      if (status < 200 || status >= 300) {
        response.destroy();
        const why = status === 401 || status === 403 ? ". It may need a sign-in, which read_page doesn't have" : "";
        throw new Error(`The page answered ${status}${why}`);
      }
      url.hash = "";
      return { url: url.href, type: response.headers["content-type"] ?? "", bytes: await body(response) };
    }
  } catch (error) {
    if (signal.aborted) throw new Error(`The page took longer than ${DOWNLOAD_MS / 1000} s to download`);
    throw error;
  }
}

function decode(bytes: Buffer, type: string): string {
  const meta = () => /<meta[^>]+charset\s*=\s*["']?([\w-]+)/i.exec(bytes.subarray(0, 2048).toString("latin1"))?.[1];
  const charset = /charset\s*=\s*"?([\w-]+)/i.exec(type)?.[1] ?? meta() ?? "utf-8";
  try {
    return new TextDecoder(charset).decode(bytes);
  } catch {
    return new TextDecoder().decode(bytes);
  }
}

function markdown(html: string, base: string): { title?: string; text: string; note?: string } {
  const turndown = new TurndownService({ headingStyle: "atx", codeBlockStyle: "fenced", bulletListMarker: "-" });
  turndown.remove(["script", "style", "noscript", "template", "iframe", "title"]);
  turndown.remove((node) => node.nodeName.toLowerCase() === "svg");
  const absolute = (href: string) => {
    try {
      return new URL(href, base).href.replace(/[()]/g, (at) => (at === "(" ? "%28" : "%29"));
    } catch {
      return undefined;
    }
  };
  turndown.addRule("links", {
    filter: (node) => node.nodeName === "A" && !!node.getAttribute("href"),
    replacement: (content, node) => {
      const href = (node as Element).getAttribute("href")!;
      const label = content.trim();
      if (!label) return "";
      // A link within the page, or one that does something, is only its words.
      const to = href.startsWith("#") || /^\s*(javascript|data):/i.test(href) ? undefined : absolute(href);
      return to ? `[${label}](${to})` : content;
    },
  });
  turndown.addRule("images", {
    filter: "img",
    replacement: (_, node) => (node as Element).getAttribute("alt")?.trim() ?? "",
  });
  const found = /<title[^>]*>([^<]*)<\/title>/i.exec(html)?.[1];
  const title = found && turndown.turndown(found).replace(/\s+/g, " ").trim().slice(0, 300);
  const text = turndown.turndown(html).trim();
  const scripted = text.length < 40 && /<script/i.test(html);
  return {
    ...(title ? { title } : {}),
    text,
    ...(scripted ? { note: "There's hardly any text: the page may need JavaScript, which read_page doesn't run." } : {}),
  };
}

async function pdf(bytes: Buffer): Promise<{ text: string; note?: string }> {
  const { extractText, getDocumentProxy } = await import("unpdf");
  let pages: string[];
  try {
    const document = await getDocumentProxy(new Uint8Array(bytes), { verbosity: 0 });
    pages = (await extractText(document, { mergePages: false })).text;
  } catch (error) {
    const why = error instanceof Error ? error.message : String(error);
    throw new Error(`The PDF couldn't be read: ${why.slice(0, 200)}`);
  }
  if (pages.every((page) => !page.trim())) return { text: "", note: "The PDF has no text: it may be scanned pages." };
  return { text: pages.map((page, at) => `[Page ${at + 1} of ${pages.length}]\n${page.trim()}`).join("\n\n") };
}

/** The bytes of a page as text, by their type. */
export async function convert(bytes: Buffer, type: string, url: string): Promise<Omit<Page, "url">> {
  const kind = type.split(";")[0]!.trim().toLowerCase();
  const start = bytes.subarray(0, 512).toString("latin1").trimStart();
  const unsaid = !kind || kind === "application/octet-stream";
  if (kind === "application/pdf" || (unsaid && start.startsWith("%PDF-"))) return pdf(bytes);
  if (kind === "text/html" || kind === "application/xhtml+xml" || (!kind && /^<(!doctype html|html)/i.test(start))) {
    return markdown(decode(bytes, type), url);
  }
  const readable = kind.startsWith("text/") || /^application\/([\w.-]+\+)?(json|xml)$/.test(kind);
  if (readable || /^image\/svg\+xml$/.test(kind) || (!kind && !bytes.includes(0))) return { text: decode(bytes, type).trim() };
  throw new Error(`read_page reads web pages, text and PDFs, not ${kind.slice(0, 80) || "a file of no stated type"}`);
}

export async function read(url: string): Promise<Page> {
  const got = await download(url);
  return { url: got.url, ...(await convert(got.bytes, got.type, got.url)) };
}

/** The process: `{"url": …}` on stdin, the page or `{"error": …}` on stdout. */
export async function main() {
  let answer: Page | { error: string };
  try {
    const { url } = JSON.parse(await new Response(Bun.stdin.stream()).text()) as { url: string };
    answer = await read(url);
  } catch (error) {
    answer = { error: error instanceof Error ? error.message : String(error) };
  }
  await new Promise<void>((done) => process.stdout.write(JSON.stringify(answer), () => done()));
}
