import type { ApiFetcher } from './types';

type Fetcher = ApiFetcher;

// MCP Registry
export async function listMcpExternal(client: Fetcher): Promise<Array<{ name: string; url?: string; command?: string; active: boolean }>> {
  return await client.fetch('/api/v1/mcp/external');
}

export type McpApproval = {
  approval_nonce?: string;
  approval_code?: string;
};

export async function addMcpExternal(
  client: Fetcher,
  req: { name: string; url?: string; command?: string; args?: string[] } & McpApproval
): Promise<{ success: boolean }> {
  return await client.fetch('/api/v1/mcp/external', {
    method: 'POST',
    body: JSON.stringify(req)
  });
}

export async function removeMcpExternal(client: Fetcher, name: string): Promise<{ success: boolean }> {
  return await client.fetch(`/api/v1/mcp/external/${encodeURIComponent(name)}`, {
    method: 'DELETE'
  });
}

export async function toggleMcpExternal(client: Fetcher, name: string, active: boolean): Promise<{ success: boolean }> {
  return await client.fetch(`/api/v1/mcp/external/${encodeURIComponent(name)}`, {
    method: 'PUT',
    body: JSON.stringify({ active })
  });
}

