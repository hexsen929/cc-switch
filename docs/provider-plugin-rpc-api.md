# Provider 插件 stdio RPC

Provider 插件包可以在 `manifest.runtime` 中声明一个绝对路径的程序和参数。安装时必须单独批准 `permissions.processExecution`。CC Switch 直接启动该程序，并通过 stdin/stdout 的单行 JSON 消息交换数据。插件日志写到 stderr，不能写进 stdout 协议流。

```json
{
  "manifest": {
    "id": "example-provider",
    "name": "Example Provider",
    "version": "1.0.0",
    "api": "^1.0",
    "runtime": {
      "command": "/absolute/path/to/provider-host",
      "args": ["--stdio"]
    },
    "capabilities": ["login", "models", "transport", "quota"],
    "permissions": {
      "processExecution": true,
      "requestDataAccess": true,
      "networkOrigins": ["https://api.example.test"],
      "secretScopes": ["pluginAccounts"]
    }
  },
  "hooks": {}
}
```

The executable path must be absolute. Runtime plugins do not use the legacy QuickJS hooks. The host keeps one process per installed plugin and package hash, so authorization sessions can span several RPC calls. The process is invalidated when the plugin is disabled, removed, or updated.

This wire contract is CC Switch's own stdio API. It does not load a Magpie plugin package directly. A bridge program can adapt an existing Magpie or OpenCode provider plugin to these methods, while direct package discovery and installation still need an adapter for Magpie's provider and account schemas.

## Request methods

Every request is a JSON line such as `{"id":1,"method":"provider.models","params":{...}}`. A normal result looks like `{"id":1,"result":{...}}`. A failure looks like `{"id":1,"error":{"message":"..."}}`.

| Method | Use |
| --- | --- |
| `provider.authorize` | Start plugin-owned sign-in. The manual Login hook can select `operation: "authorize"` or omit the operation. |
| `provider.callback` | Finish an authorization session. Select `operation: "callback"` in the Login hook and pass its session and callback code. |
| `provider.apiKey` | Add an API-key account. |
| `provider.import` | Import an account. |
| `provider.logout` | Remove an account. |
| `provider.refresh` | Refresh account credentials. |
| `provider.models` | Return a model list or `{ "models": [...] }`. |
| `provider.usage` | Return quota or usage data. To show it in the plugin panel, return the shared `SubscriptionQuota` shape with `credentialStatus`, `success`, `tiers`, `extraUsage`, `error`, and `queriedAt`. |
| `provider.fetch` | Send a Provider request. The gateway uses the streaming RPC form for requests routed through the plugin. |

The plugin receives only the account settings and plugin settings approved by the user, along with provider and request metadata. The account settings are isolated by Provider card id, so users can create several cards for one plugin. Each method must return the shape expected by that operation. Model items require a non-empty `id`.

Plugin model catalogs are saved as `pluginModels` on the Provider card and included in the model picker used by routing rules. Standard quota results are stored as `pluginQuota` and rendered with the existing quota view in the Provider plugin panel.

## Streaming transport

For `provider.fetch`, the plugin sends one response head, any number of data chunks, and a terminal result. Chunk data is base64 encoded.

```json
{"id":2,"event":"head","status":200,"headers":{"content-type":"text/event-stream"}}
{"id":2,"event":"chunk","data":"ZGF0YTogLi4uXG5cblxu"}
{"id":2,"result":null}
```

The host bounds each protocol frame, response headers, queued frames, in-flight calls, and total response bytes. It returns `credit` only after the caller has polled the previous chunk, which keeps a slow client from accumulating an unbounded response. When the client disconnects or the request times out, the host sends `abort`. If the plugin does not finish cancellation, CC Switch terminates its process and starts a fresh one on the next call. Other calls sharing that process may also be interrupted by this fallback.

The plugin should pause a stream when its credit window is empty, add the received credit to that stream, and stop the stream when it receives an abort notification.

```json
{"method":"credit","params":{"id":2,"n":8192}}
{"method":"abort","params":{"id":2}}
```

## Permission boundary

Runtime execution runs with the desktop user's operating-system permissions. `processExecution` is a distinct install grant. It does not confine filesystem or network access to the manifest's listed origins. Those exact-origin checks apply to QuickJS hooks, while an approved runtime process can use any access available to that user. The UI displays the executable path before the grant is accepted. Runtime plugins should be installed only from sources the user trusts.

The current RPC interface provides plugin-owned authorization, model, usage, and streaming request calls. Login can start `provider.authorize` and finish `provider.callback` by pasting the callback code. Account and quota results are still stored through the existing Provider-card settings path, and are not yet presented as the shared Auth Center account list or quota dashboard. Refreshed plugin models are stored on the card but are not yet added to every client's shared model selector.
