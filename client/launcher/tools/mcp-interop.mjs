// Run via the ignored local_sdk_interop Rust test. See the MCP refactor report.
import assert from "node:assert/strict";
import { Client, StreamableHTTPClientTransport } from "@modelcontextprotocol/client";
import { Client as LegacyClient } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport as LegacyTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

const url = new URL(process.argv[2]);
assert.equal(url.hostname, "127.0.0.1");
const http = globalThis.fetch;
let versions = [];
globalThis.fetch = async (target, options) => {
    const request = new Request(target, options);
    if (request.method === "POST") {
        const { method } = await request.clone().json();
        const version = request.headers.get("mcp-protocol-version");
        console.log(method, version);
        if (version) versions.push(version);
    }
    const response = await http(request);
    if (response.status >= 400 && request.method === "POST") console.error(await response.clone().text());
    return response;
};

async function exercise(client, transport, version) {
    versions = [];
    try {
        await client.connect(transport);
        if (client.discover) {
            const discovery = await client.discover();
            assert.deepEqual(discovery.supportedVersions, ["2026-07-28", "2025-11-25"]);
        } else {
            await client.ping();
        }
        const { tools } = await client.listTools();
        assert.equal(tools.length, 31);
        const status = await client.callTool({ name: "launcher_status_get", arguments: {} });
        assert.equal(status.isError, false);
        const help = await client.callTool({ name: "host_query", arguments: { action: "help", topic: "list" } });
        assert.match(help.content[0].text, /Example:/);
        assert.deepEqual([...new Set(versions)], [version]);
        return tools.map(t => t.name);
    } finally {
        await client.close();
    }
}

const info = { name: "rdi-interop", version: "1" };
async function main() {
    const legacy = await exercise(new LegacyClient(info), new LegacyTransport(url), "2025-11-25");
    const modern = await exercise(new Client(info, { versionNegotiation: { mode: "auto" } }), new StreamableHTTPClientTransport(url), "2026-07-28");
    assert.deepEqual(modern, legacy);
}
main().catch(error => { console.error(error); process.exitCode = 1; });
