// AIDB API Client

import { loadSettings } from '../lib/settings';

// The server mounts its API under /api (crates/api/src/router.rs). `aidb start --ui-dir` and
// `npm run dev` (through the proxy in vite.config.ts) both serve this UI on the same origin, so
// /api is the default. The API endpoint in Settings (a server origin such as
// http://localhost:8080) takes precedence; VITE_API_URL replaces the whole default base at
// build time (include the /api prefix, no trailing slash).
function apiBase(): string {
  const endpoint = loadSettings().apiEndpoint.trim().replace(/\/+$/, '');
  if (endpoint) return `${endpoint}/api`;
  return import.meta.env.VITE_API_URL || '/api';
}

// Every /api/v1 route needs an agent's bearer token (crates/api/src/auth.rs). The admin UI
// keeps the token the user enters in Settings in this tab's sessionStorage, apart from the
// exported settings file, and sends it with every request. sessionStorage ends with the tab,
// so a token is never left on disk. Earlier versions kept it in localStorage: a token found
// there moves into this tab's session and is removed from disk.
const TOKEN_KEY = 'aidb-api-token';

function moveTokenOffDisk(): void {
  try {
    const stored = localStorage.getItem(TOKEN_KEY);
    if (stored === null) return;
    if (!sessionStorage.getItem(TOKEN_KEY)) {
      sessionStorage.setItem(TOKEN_KEY, stored);
    }
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    // Storage blocked: nothing was stored
  }
}

moveTokenOffDisk();

export function getApiToken(): string {
  try {
    return sessionStorage.getItem(TOKEN_KEY) ?? '';
  } catch {
    return '';
  }
}

export function setApiToken(token: string): void {
  try {
    if (token) {
      sessionStorage.setItem(TOKEN_KEY, token);
    } else {
      sessionStorage.removeItem(TOKEN_KEY);
    }
  } catch {
    // Storage blocked (private window): the token lasts until the page closes
  }
}

/** An HTTP error from the server, with its status and the server's message */
export class ApiError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
  }
}

/** The server's error message from a failed response: `{"error": ...}` or plain text */
async function errorMessage(response: Response): Promise<string> {
  const text = await response.text();
  let message = text;
  try {
    const body = JSON.parse(text);
    if (body && typeof body.error === 'string') message = body.error;
  } catch {
    // Not JSON: use the text as it is
  }
  if (response.status === 401) {
    return `${message || 'Not signed in'}. Enter an admin or agent token in Settings.`;
  }
  return message || `Request failed: ${response.status} ${response.statusText}`;
}

export interface HealthResponse {
  status: 'healthy' | 'unhealthy';
  version: string;
}

// GET /api/ready (ReadyResponse in crates/api/src/handlers/health.rs). The server answers 503
// with the same body when it is not ready.
export interface ReadyResponse {
  status: 'ready' | 'not_ready';
  version: string;
  storage: string;
  wal: string;
  wal_sequence: number | null;
}

export interface WhoAmI {
  id: string;
  name: string;
  capabilities: string[];
  is_admin: boolean;
}

export interface Metrics {
  memory_objects: number;
  queries_total: number;
  requests_total: number;
  uptime_seconds: number;
}

export interface MemoryObject {
  id: string;
  agent_id: string;
  scope_id: string;
  content: string;
  modality: string;
  created_at: string;
  updated_at: string;
  /** Relevance from 0 to 1, decaying with time since the last access */
  decay_score?: number;
  access_count?: number;
  /** ISO time the memory expires, or '' without a TTL */
  expires_at?: string;
  metadata?: Record<string, unknown>;
}

// The memory is stored on behalf of the agent whose token signs the request
export interface CreateMemoryRequest {
  scope_id: string;
  content: string;
  modality?: string;
  metadata?: Record<string, unknown>;
}

export interface ListMemoriesParams {
  limit?: number;
  offset?: number;
  text?: string;
  scope_id?: string;
}

export interface QueryRequest {
  query: string;
  limit?: number;
}

export interface QueryResult {
  memories: MemoryObject[];
  execution_time_ms: number;
}

// A memory as the server sends it (MemoryResponse in crates/api/src/handlers/memory.rs,
// QueryResultItem in query.rs): no agent_id, null content for non-text memories, and
// timestamps in Unix seconds (query results carry none).
type MemoryWire = Omit<
  MemoryObject,
  'agent_id' | 'content' | 'created_at' | 'updated_at' | 'expires_at'
> & {
  agent_id?: string;
  content: string | null;
  created_at?: number;
  updated_at?: number;
  expires_at?: number | null;
};

function fromUnixSeconds(seconds?: number): string {
  return seconds === undefined ? '' : new Date(seconds * 1000).toISOString();
}

function toMemoryObject(memory: MemoryWire): MemoryObject {
  return {
    ...memory,
    agent_id: memory.agent_id ?? '',
    content: memory.content ?? '',
    created_at: fromUnixSeconds(memory.created_at),
    updated_at: fromUnixSeconds(memory.updated_at),
    expires_at: fromUnixSeconds(memory.expires_at ?? undefined),
  };
}

// Access Control Types (AgentResponse in crates/api/src/handlers/agents.rs)
export interface Agent {
  id: string;
  name: string;
  /** The agent's private scope */
  scope_id: string;
  /** Team and org scopes above it, or '' */
  team_id: string;
  org_id: string;
  status: 'active' | 'suspended' | 'archived';
  capabilities: string[];
  created_at: string;
  last_active_at: string;
  /** When the agent's token stops working (RFC 3339), or null for no expiry */
  token_expires_at?: string | null;
}

/** A new token for an agent; the old one stops working at once */
export interface RotateTokenResponse {
  id: string;
  token: string;
  token_expires_at?: string | null;
}

/** Capability names the server accepts (crates/api/src/auth.rs) */
export const CAPABILITIES = [
  'read',
  'write',
  'promote',
  'delete',
  'manage_agents',
  'manage_team',
  'manage_org',
  'audit',
];

export interface CreateAgentRequest {
  name: string;
  /** Team, org or "global" scope to place the agent's new private scope under */
  scope_id: string;
  capabilities?: string[];
}

export interface CreateAgentResponse {
  id: string;
  name: string;
  scope_id: string;
  token: string;
}

export interface UpdateAgentRequest {
  name?: string;
  status?: 'active' | 'suspended' | 'archived';
  capabilities?: string[];
}

export interface PolicyCondition {
  condition_type: string;
  value: string;
}

export interface Policy {
  id: string;
  name: string;
  description: string;
  effect: string;
  conditions: PolicyCondition[];
  priority: number;
  enabled: boolean;
  created_at: string;
}

export interface CreatePolicyRequest {
  name: string;
  description?: string;
  effect: string;
  conditions: PolicyCondition[];
  priority?: number;
}

export interface UpdatePolicyRequest {
  name?: string;
  description?: string;
  effect?: string;
  conditions?: PolicyCondition[];
  priority?: number;
  enabled?: boolean;
}

export interface Scope {
  id: string;
  name: string;
  scope_type: string;
  parent_id?: string;
  description: string;
  agent_count: number;
  memory_count: number;
  created_at: string;
}

export interface CreateScopeRequest {
  name: string;
  scope_type: string;
  parent_id?: string;
  description?: string;
}

export interface UpdateScopeRequest {
  name?: string;
  description?: string;
}

export interface AuditLogEntry {
  id: string;
  timestamp: string;
  agent_id: string;
  agent_name: string;
  action: string;
  resource_type: string;
  resource_id: string;
  result: string;
  details?: string;
}

export interface AuditLogQuery {
  agent_id?: string;
  action?: string;
  result?: string;
  from?: string;
  to?: string;
  page?: number;
  per_page?: number;
}

class ApiClient {
  private async fetchOk(path: string, options?: RequestInit): Promise<Response> {
    const headers = new Headers(options?.headers);
    const token = getApiToken();
    if (token) headers.set('Authorization', `Bearer ${token}`);

    const response = await fetch(`${apiBase()}${path}`, { ...options, headers });

    if (!response.ok) {
      throw new ApiError(response.status, await errorMessage(response));
    }

    return response;
  }

  private async request<T>(path: string, options?: RequestInit): Promise<T> {
    const response = await this.fetchOk(path, {
      ...options,
      headers: {
        'Content-Type': 'application/json',
        ...options?.headers,
      },
    });

    // The agent, policy and scope DELETE handlers answer 204 No Content, which has no body to parse.
    if (response.status === 204) {
      return undefined as T;
    }

    return response.json();
  }

  // Health endpoints
  async getHealth(): Promise<HealthResponse> {
    return this.request<HealthResponse>('/health');
  }

  // Readiness answers 503 with a body when the store cannot serve requests
  async getReady(): Promise<ReadyResponse> {
    const response = await fetch(`${apiBase()}/ready`);
    if (response.status !== 200 && response.status !== 503) {
      throw new ApiError(response.status, await errorMessage(response));
    }
    return response.json();
  }

  // The agent the stored token belongs to
  async whoami(): Promise<WhoAmI> {
    return this.request<WhoAmI>('/v1/whoami');
  }

  // Metrics endpoint
  async getMetrics(): Promise<Metrics> {
    const response = await this.fetchOk('/metrics');
    return this.parsePrometheusMetrics(await response.text());
  }

  private parsePrometheusMetrics(text: string): Metrics {
    const metrics: Metrics = {
      memory_objects: 0,
      queries_total: 0,
      requests_total: 0,
      uptime_seconds: 0,
    };

    const lines = text.split('\n');
    for (const line of lines) {
      if (line.startsWith('#') || !line.trim()) continue;

      const match = line.match(/^(\w+)\s+([\d.]+)/);
      if (match) {
        const [, name, value] = match;
        switch (name) {
          case 'aidb_memory_objects_total':
            metrics.memory_objects = parseInt(value, 10);
            break;
          case 'aidb_queries_total':
            metrics.queries_total = parseInt(value, 10);
            break;
          case 'aidb_requests_total':
            metrics.requests_total = parseInt(value, 10);
            break;
          case 'aidb_uptime_seconds':
            metrics.uptime_seconds = parseFloat(value);
            break;
        }
      }
    }

    return metrics;
  }

  // Memory CRUD endpoints
  async createMemory(data: CreateMemoryRequest): Promise<MemoryObject> {
    const memory = await this.request<MemoryWire>('/v1/memories', {
      method: 'POST',
      body: JSON.stringify(data),
    });
    return toMemoryObject(memory);
  }

  async getMemory(id: string): Promise<MemoryObject> {
    return toMemoryObject(await this.request<MemoryWire>(`/v1/memories/${id}`));
  }

  async updateMemory(id: string, data: Partial<CreateMemoryRequest>): Promise<MemoryObject> {
    const memory = await this.request<MemoryWire>(`/v1/memories/${id}`, {
      method: 'PUT',
      body: JSON.stringify(data),
    });
    return toMemoryObject(memory);
  }

  async deleteMemory(id: string): Promise<void> {
    await this.request<void>(`/v1/memories/${id}`, {
      method: 'DELETE',
    });
  }

  // One page of matching memories, and how many match in all
  async listMemories(params?: ListMemoriesParams): Promise<{ memories: MemoryObject[]; total: number }> {
    const body: ListMemoriesParams = { ...params };
    if (!body.text) delete body.text;
    if (!body.scope_id) delete body.scope_id;
    const { memories, total } = await this.request<{ memories: MemoryWire[]; total: number }>(
      '/v1/memories/list',
      {
        method: 'POST',
        body: JSON.stringify(body),
      },
    );
    return { memories: memories.map(toMemoryObject), total };
  }

  // Query endpoint
  async executeQuery(query: string, limit?: number): Promise<QueryResult> {
    const startedAt = performance.now();
    // The server answers {results, count} (QueryResponse in crates/api/src/handlers/query.rs) and
    // does not report its execution time, so execution_time_ms is the round trip.
    const { results } = await this.request<{ results: MemoryWire[] }>('/v1/query', {
      method: 'POST',
      body: JSON.stringify({ query, limit }),
    });
    return {
      memories: results.map(toMemoryObject),
      execution_time_ms: performance.now() - startedAt,
    };
  }

  // Agent endpoints
  async listAgents(): Promise<{ agents: Agent[] }> {
    return this.request<{ agents: Agent[] }>('/v1/agents');
  }

  async getAgent(id: string): Promise<Agent> {
    return this.request<Agent>(`/v1/agents/${id}`);
  }

  async createAgent(data: CreateAgentRequest): Promise<CreateAgentResponse> {
    return this.request<CreateAgentResponse>('/v1/agents', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  async updateAgent(id: string, data: UpdateAgentRequest): Promise<Agent> {
    return this.request<Agent>(`/v1/agents/${id}`, {
      method: 'PUT',
      body: JSON.stringify(data),
    });
  }

  async deleteAgent(id: string): Promise<void> {
    await this.request<void>(`/v1/agents/${id}`, {
      method: 'DELETE',
    });
  }

  /** Issue a new token for an agent (optionally valid for ttlDays); the old one is revoked */
  async rotateAgentToken(id: string, ttlDays?: number): Promise<RotateTokenResponse> {
    return this.request<RotateTokenResponse>(`/v1/agents/${encodeURIComponent(id)}/token`, {
      method: 'POST',
      body: JSON.stringify(ttlDays ? { ttl_days: ttlDays } : {}),
    });
  }

  // Policy endpoints
  async listPolicies(): Promise<{ policies: Policy[] }> {
    return this.request<{ policies: Policy[] }>('/v1/policies');
  }

  async getPolicy(id: string): Promise<Policy> {
    return this.request<Policy>(`/v1/policies/${id}`);
  }

  async createPolicy(data: CreatePolicyRequest): Promise<Policy> {
    return this.request<Policy>('/v1/policies', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  async updatePolicy(id: string, data: UpdatePolicyRequest): Promise<Policy> {
    return this.request<Policy>(`/v1/policies/${id}`, {
      method: 'PUT',
      body: JSON.stringify(data),
    });
  }

  async deletePolicy(id: string): Promise<void> {
    await this.request<void>(`/v1/policies/${id}`, {
      method: 'DELETE',
    });
  }

  // Scope endpoints
  async listScopes(): Promise<{ scopes: Scope[] }> {
    return this.request<{ scopes: Scope[] }>('/v1/scopes');
  }

  async getScope(id: string): Promise<Scope> {
    return this.request<Scope>(`/v1/scopes/${id}`);
  }

  async createScope(data: CreateScopeRequest): Promise<Scope> {
    return this.request<Scope>('/v1/scopes', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  async updateScope(id: string, data: UpdateScopeRequest): Promise<Scope> {
    return this.request<Scope>(`/v1/scopes/${id}`, {
      method: 'PUT',
      body: JSON.stringify(data),
    });
  }

  async deleteScope(id: string): Promise<void> {
    await this.request<void>(`/v1/scopes/${id}`, {
      method: 'DELETE',
    });
  }

  // Audit log endpoints
  async listAuditLogs(query?: AuditLogQuery): Promise<{ entries: AuditLogEntry[]; total: number; page: number; per_page: number }> {
    const params = new URLSearchParams();
    if (query?.agent_id) params.set('agent_id', query.agent_id);
    if (query?.action) params.set('action', query.action);
    if (query?.result) params.set('result', query.result);
    if (query?.from) params.set('from', query.from);
    if (query?.to) params.set('to', query.to);
    if (query?.page) params.set('page', query.page.toString());
    if (query?.per_page) params.set('per_page', query.per_page.toString());

    const queryString = params.toString();
    const path = queryString ? `/v1/audit?${queryString}` : '/v1/audit';
    return this.request<{ entries: AuditLogEntry[]; total: number; page: number; per_page: number }>(path);
  }
}

export const api = new ApiClient();
