# Provider 插件 stdio RPC

CC Switch supports two Provider runtime forms. An OpenCode v1 npm package or local package directory can be declared with `runtime.package`. Node.js 20+ is the default. Pick Bun when a plugin uses Bun-specific APIs. A separate custom stdio executable can be declared with `runtime.command` and `runtime.args`.

```json
{
  "manifest": {
    "id": "example-provider",
    "name": "Example Provider",
    "version": "1.0.0",
    "api": "^1.0",
    "runtime": {
      "package": {
        "source": "@example/provider-plugin@1.2.3",
        "runtime": "node",
        "providerId": "example"
      }
    },
    "capabilities": ["login", "models", "transport", "quota"],
    "permissions": {
      "processExecution": true,
      "requestDataAccess": true,
      "networkOrigins": [
        "https://api.example.test",
        "https://registry.npmjs.org"
      ],
      "secretScopes": ["pluginAccounts"]
    }
  },
  "hooks": {}
}
```

The npm source must name an exact package version. Package files and private account data are stored under the user's CC Switch data directory. npm installation is enabled only when `https://registry.npmjs.org` appears in both the manifest request and the user's grants. The executable path for a custom stdio plugin must be absolute. Runtime plugins do not use the legacy QuickJS hooks. The host keeps one process per installed plugin and content hash, so authorization sessions can span several RPC calls. The process is invalidated when the plugin is disabled, removed, updated, or rolled back.

The package runtime loads OpenCode v1 server plugin exports, discovers their Provider IDs, Search APIs, and tools, and adapts their auth, models, loader/fetch, refresh, and usage hooks to these CC Switch RPC methods. It also reads Magpie's optional `auth.options` declarations and presents per-Provider boolean choices on each bound account card. The selected values are passed to `input.magpie.option()` and `input.magpie.options()` for sign-in, model, quota, and transport calls. `confirm` text is shown before enabling an option, and `filtersModels` is surfaced beside the choice. Magpie Search APIs that declare `auth` can use an explicitly selected account belonging to that same plugin Provider. The search hook receives that account only through `ctx.getAuth()`.

This gives compatible OpenCode v1 Magpie Provider packages a direct package-host path. For tools, explicitly opt into the `tools` capability during installation. CC Switch exposes those OpenCode `tool` hooks from `/mcp/cc-switch/plugin-tools`, namespaced as `plugin-id::tool-name`, and can add that server to a selected managed client from the Provider plugin panel. Middleware hooks include `onRequest`, per-provider `onProvider`, `onAccount` skip, `onEvent`, non-streaming `onResponse`, routing strategies, and sanitized `onUsage`. Request state and the opaque account reference continue across a request's hooks. Async `magpie.hooks` preserve model/tools/stream fields and run `onRequest`, `onResponse`, and `onSignIn`. Responses API streams pass their completed response to `onResponse`; other SSE streams pass a bounded event summary. `onSignIn` is currently emitted on explicit Provider logout only. Hook timeouts and invalid strategy output preserve the prior request or provider order.

The Page bridge supports request-ID `ready`, live theme and visibility notifications, plugin-scoped options, permission-gated aggregate reads, PNG copy/save, declared loopback service proxying, dynamic panel sizing, Provider/Agent action context, and `openPlugin` links to the matching npm package page. `openPlugin` opens npm in the system browser rather than a Magpie-style in-window plugin sheet. Panels mount in the agents, usage, settings and add/edit provider form slots. A page's `service.option` reads its saved Page options and selects the declared loopback port. A page replacement navigator and true keep-alive/stop-on-idle process lifecycle are not implemented. Tools do not yet receive Magpie Library skill context.

| Magpie community extension           | CC Switch status                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| ------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| OpenCode v1 Provider/auth            | Package install, Provider discovery, login, models, transport, usage, manual check-in, account action buttons, Provider options and selected-account Search APIs have an adapter. Scheduled check-ins, `auth.calls` history and Magpie account-store migration are not included.                                                                                                                                                                                                                                                             |
| Pi Provider packages                 | A limited adapter loads static Pi package registrations with `streamSimple`, static model lists, and API-key access. It maps Anthropic Messages requests into Pi contexts and streams replies back. Native Pi transport, dynamic `session_start` models, Pi OAuth prompts/refresh, and full Pi event/signature fidelity are not included. TypeScript extension entries may require Bun.                                                                                                                                                      |
| Tools                                | OpenCode tool hooks are exposed through the authenticated plugin-tools MCP endpoint. Magpie Library skill context is not included.                                                                                                                                                                                                                                                                                                                                                                                                           |
| Gateway hooks                        | Async `magpie.hooks` support protected request mutation, request state, `onResponse`, and explicit logout `onSignIn`. Responses streams use their completed response; other SSE streams use a bounded event summary. `onSignIn` remains limited to explicit Provider logout.                                                                                                                                                                                                                                                                 |
| Middleware strategies/usage observer | `magpie.middleware` supports request/provider/account/event/response callbacks, account skip, routing strategies and sanitized usage callbacks. Middleware response hooks rewrite bounded non-streaming JSON; streamed events are available to `onEvent`. Invalid strategy output, errors and timeouts preserve the previous route/request.                                                                                                                                                                                                  |
| Search API/page reader               | API-key, URL, same-plugin Provider-account auth, and page reads run through Web Search MCP. Search configuration and fallback remain owned by Web Search MCP.                                                                                                                                                                                                                                                                                                                                                                                |
| Agent                                | Approved Magpie and CC Switch Provider packages can be discovered. `connect`/`own` run in bounded QuickJS. JSON and JSONC files under the user's home directory get preview, Apply and rollback. JSONC comments around patched object members are preserved. Replaced arrays may lose comments inside the changed array. Startup, launch, Library, WSL, aliases and settings are not included. Provider and Agent actions pass only the selected row identity.                                                                               |
| Page/Panel/Actions                   | Declared pages run in an isolated no-network iframe. The bridge supports ready, live theme/visibility callbacks, plugin-scoped options, permission-gated aggregate reads, PNG copy/save, declared loopback services, dynamic panel height and Provider/Agent actions. `openPlugin` opens the npm package page externally rather than in a Magpie-style sheet. Panels mount in the agents, usage, settings and add/edit provider form slots. Page replacement, a true page navigator and keep-alive/stop-on-idle lifecycle remain incomplete. |
| `privacyRules`                       | Helper spans feed local request masking. Category switches are user-selectable. Unknown labels, invalid spans, errors and timeouts fail closed.                                                                                                                                                                                                                                                                                                                                                                                              |
| `privacyModels`                      | Users can add versions with absolute local weight paths, select one for request masking, set the minimum score, and test whether its helper loads. Weight downloading and catalogue lifecycle remain unavailable.                                                                                                                                                                                                                                                                                                                            |

Magpie's built-in Go `pluginrt` system separately registers budget, gateway, groups, library, middleware, OTel, redact, rotation, routing, search, sessions, tools, usage and warmups. Those built-in Go modules are not npm community packages and are not loaded by the OpenCode package host. This compatibility work covers community package extension declarations and does not port that separate built-in runtime.

Magpie Agent packages can be discovered in Magpie's installed package folder or approved CC Switch Provider packages. Their synchronous and Promise-returning `connect`/`own` exports run in a bounded QuickJS context. The connector supports JSON/JSONC configuration paths under the user's home directory, preview, guarded Apply and rollback. It does not implement all Agent startup, launch, Library, WSL, aliases, or settings behavior. Search APIs support API keys, URLs, page reads, and explicitly selected accounts belonging to the same plugin Provider.

OpenCode's TUI, sessions and workspace server surfaces are outside this adapter. Standard JavaScript plugins use Node.js. Plugins which call `Bun.*`, or provide only TypeScript source entry points that Node.js cannot load directly, require the Bun engine or a compatible build step.

## Request methods

Every request is a JSON line such as `{"id":1,"method":"provider.models","params":{...}}`. A normal result looks like `{"id":1,"result":{...}}`. A failure looks like `{"id":1,"error":{"message":"..."}}`.

| Method               | Use                                                                                                                                                                                          |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `provider.authorize` | Start plugin-owned sign-in. The manual Login hook can select `operation: "authorize"` or omit the operation.                                                                                 |
| `provider.callback`  | Finish an authorization session. Select `operation: "callback"` in the Login hook and pass its session and callback code.                                                                    |
| `provider.apiKey`    | Add an API-key account.                                                                                                                                                                      |
| `provider.import`    | Import an account.                                                                                                                                                                           |
| `provider.logout`    | Remove an account.                                                                                                                                                                           |
| `provider.refresh`   | Refresh account credentials.                                                                                                                                                                 |
| `provider.keepAlive` | Run the OpenCode/Magpie expiry-window refresh decision for this account. Normal model, usage and fetch calls also refresh expired OAuth tokens before running their hook.                    |
| `provider.checkin`   | Run a package's optional OpenCode/Magpie account check-in hook.                                                                                                                              |
| `provider.models`    | Return a model list or `{ "models": [...] }`.                                                                                                                                                |
| `provider.usage`     | Return quota or usage data. To show it in the plugin panel, return the shared `SubscriptionQuota` shape with `credentialStatus`, `success`, `tiers`, `extraUsage`, `error`, and `queriedAt`. |
| `provider.fetch`     | Send a Provider request. The gateway uses the streaming RPC form for requests routed through the plugin.                                                                                     |

Package accounts and OAuth tokens are kept in a private plugin-owned store, separated by OpenCode Provider ID and CC Switch card ID. Runtime methods receive the selected Provider/card context, and the plugin host gives auth methods access only to that account namespace. Credentials are never returned to the UI. Custom stdio plugins follow the legacy plugin-account grant and card settings contract.

Plugin model catalogs are saved as `pluginModels` on the Provider card and included in the model picker used by routing rules. Standard quota results are stored as `pluginQuota` and rendered with the existing quota view in the Provider plugin panel.

## Plugin tools over MCP

OpenCode `tool` hooks are listed and called through the local authenticated MCP gateway at `/mcp/cc-switch/plugin-tools`. Opt into the `tools` capability during package installation, then choose a client and add the plugin tools MCP server in the Provider plugin panel. Names are namespaced as `plugin-id::tool-name` so packages cannot shadow each other. Only enabled runtime packages with the `tools` capability appear. Remote calls require LAN sharing and a gateway key whose application, plugin, and model scopes permit the call. Tool code runs with the approved runtime process permissions.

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

Runtime execution runs with the desktop user's operating-system permissions. `processExecution` is a distinct install grant. It does not confine filesystem or network access to the manifest's listed origins. Those exact-origin checks apply to QuickJS hooks, while an approved runtime process can use any access available to that user. The UI displays the package source and selected engine before the grant is accepted. Runtime packages should be installed only from sources the user trusts.

The plugin panel discovers Provider IDs, auth method prompts, and Provider options. It supports API-key and OAuth code/auto login, cancellation, import, logout, refresh, check-in, and keep-alive. Models appear in route-rule model pickers. Standard quota results render in the Provider card with the shared quota view. The OpenCode-specific Auth Center account list, automatic scheduled check-ins, UI slots, tools, and arbitrary Magpie plugin hooks are outside this package adapter.
