import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import {
  LATEST_PROTOCOL_VERSION,
  SUPPORTED_PROTOCOL_VERSIONS,
} from "@modelcontextprotocol/sdk/types.js";
import { MCP_ENV_OUTPUT_WITHHELD_MESSAGE } from "./inspect-projections.ts";
import {
  MCP_LOG_RESULT_CUT_NOTE,
  MCP_TOOL_RESULT_CUT_NOTE,
} from "./result-budget.ts";
import {
  createMcpServer,
  MCP_REFUSALS,
  MCP_UNKNOWN_TOOL_MESSAGE,
} from "./server.ts";

/** Export the negotiated public interface. No tool call, workspace probe or client config. */
export async function mcpCatalog(): Promise<string> {
  const server = createMcpServer({
    cwd: "/",
    env: { HOME: "/" },
  });
  const client = new Client({ name: "hack-catalog", version: "1" });
  const [clientEnd, serverEnd] = InMemoryTransport.createLinkedPair();
  try {
    await server.connect(serverEnd);
    await client.connect(clientEnd);
    const { tools } = await client.listTools();
    const { prompts } = await client.listPrompts();
    const outputSchema = tools[0]?.outputSchema;
    if (
      !outputSchema ||
      tools.some((tool) => !Bun.deepEquals(tool.outputSchema, outputSchema))
    ) {
      throw new Error("MCP tools no longer share one output schema");
    }
    // Request the server's public no-inventory prompt. Only the server
    // chooses which context to render when the client omits repoRoot.
    const { messages } = await client.getPrompt({
      name: "hack-init",
      arguments: {},
    });
    const content = messages[0]?.content;
    if (messages.length !== 1 || content?.type !== "text") {
      throw new Error("Expected one text message in the MCP onboarding prompt");
    }
    const gap = content.text
      .split("\n")
      .find((line) => line.startsWith("- Not run:"));
    if (!gap) {
      throw new Error("Missing MCP onboarding inventory gap");
    }
    const catalog = {
      protocol: LATEST_PROTOCOL_VERSION,
      supported: SUPPORTED_PROTOCOL_VERSIONS,
      capabilities: client.getServerCapabilities(),
      name: client.getServerVersion()?.name,
      prompts,
      gap,
      fields: tools.map((tool) =>
        Object.keys(tool.inputSchema.properties ?? {})
      ),
      tools: tools.map(({ outputSchema: _schema, ...tool }) => tool),
      outputSchema,
      envWithheld: MCP_ENV_OUTPUT_WITHHELD_MESSAGE,
      refusals: MCP_REFUSALS,
      unknownTool: MCP_UNKNOWN_TOOL_MESSAGE,
      resultCut: MCP_TOOL_RESULT_CUT_NOTE,
      logCut: MCP_LOG_RESULT_CUT_NOTE,
    };
    return `${JSON.stringify(catalog, null, 2)}\n`;
  } finally {
    await client.close();
    await server.close();
  }
}
