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

This gives compatible OpenCode v1 Magpie Provider packages a direct package-host path. For tools, explicitly opt into the `tools` capability during installation. CC Switch exposes those OpenCode `tool` hooks from `/mcp/cc-switch/plugin-tools`, namespaced as `plugin-id::tool-name`, and can add that server to a selected managed client from the Provider plugin panel. The granted Gateway hooks also include Magpie `onRequest`, per-provider `onProvider`, buffered-response `onResponse`, streamed `onEvent`, and managed-subscription `onAccount` skip callbacks when CC Switch account failover is enabled. At present `onSignIn` is emitted on explicit Provider logout only. Middleware strategies can be selected as `plugin:<plugin-id>/<strategy-name>` and receive a bounded candidate list. Invalid strategy output, errors, and timeouts keep the previous provider order. `onUsage` is called in the background with aggregate fields only, excluding request content, session ids, headers, credentials, and error text. Streaming `onResponse` currently receives a null reply rather than Magpie’s consolidated stream result.

This remains a partial Magpie adapter. Magpie `privacyRules` declarations can run through the verified greeting plus binary helper protocol and contribute spans to local request masking. Magpie `privacyModels` options use the Magpie `models` array shape, append the selected absolute weights path to the launcher arguments, and run through the same local request-masking pipeline. Users provide local weights paths manually. Neither type is downloaded or managed through Magpie's global model catalogue yet. Invalid spans, unknown labels, helper startup errors, and timeouts fail closed. Provider and Agent menus can open an isolated package page and send only the action id and selected row identity. The page bridge now supports request-ID `ready`, theme/visibility callbacks, plugin-scoped options, and the permission-gated aggregate reads for usage and provider lists. Real page service, panel slots, replacement, image operations, and keep-alive lifecycle are not implemented. Tools do not yet receive Magpie Library skill context.

| Magpie community extension           | CC Switch status                                                                                                                                                                                                                                                                                                                                                                       |
| ------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| OpenCode v1 Provider/auth            | Package install, Provider discovery, login, models, transport, usage, manual check-in, account action buttons, Provider options and selected-account Search APIs have an adapter. Scheduled check-ins, `auth.calls` history and Magpie account-store migration are not included.                                                                                                       |
| Pi Provider packages                 | Not loaded. The package host currently targets OpenCode v1 server exports.                                                                                                                                                                                                                                                                                                             |
| Tools                                | OpenCode tool hooks are exposed through the authenticated plugin-tools MCP endpoint. Magpie Library skill context is not included.                                                                                                                                                                                                                                                     |
| Gateway hooks                        | `onRequest`, per-provider `onProvider`, buffered `onResponse`, streamed `onEvent`, explicit logout `onSignIn`, and managed-account `onAccount` skip callbacks have initial bridges. `onAccount` only participates in CC Switch subscription-account failover. Streaming `onResponse` currently receives a null reply, and some transformed streaming paths may bypass event callbacks. |
| Middleware strategies/usage observer | A strategy can be selected as `plugin:<plugin-id>/<strategy-name>`. Invalid order, error and timeout preserve the current order. `onUsage` receives an aggregate row without request body, session id, headers, credentials or error text. Magpie diagnostics and complete middleware account behavior are not included.                                                               |
| Search API/page reader               | API-key, URL, same-plugin Provider-account auth, and page reads run through Web Search MCP. Search configuration and fallback remain owned by Web Search MCP.                                                                                                                                                                                                                          |
| Agent                                | Approved Magpie and CC Switch Provider packages can be discovered. `connect`/`own` run in bounded QuickJS. JSON files under the user's home directory get preview, Apply and rollback. Startup, launch, Library, WSL, aliases and settings are not included. Provider and Agent menu actions open the page with only the selected row identity. |
| Page/Panel/Provider Action           | Declared HTML can be previewed in an isolated no-network iframe. Provider and Agent Actions pass only action id and row identity. The bridge supports `ready`, theme/visibility callbacks, plugin-scoped options, and permission-gated aggregate reads. Actual panel slots, local service, replacement, image operations and keep-alive lifecycle are not included. |
| `privacyRules`                       | Helper spans feed local request masking. Category switches are user-selectable. Unknown labels, invalid spans, errors and timeouts fail closed.                                                                                                                                                                                                                                        |
| `privacyModels`                      | Users can add versions with absolute local weight paths, select one for request masking, set the minimum score, and test whether its helper loads. Weight downloading and catalogue lifecycle remain unavailable.                                                                                                                                                                      |

Magpie's built-in Go `pluginrt` system separately registers budget, gateway, groups, library, middleware, OTel, redact, rotation, routing, search, sessions, tools, usage and warmups. Those built-in Go modules are not npm community packages and are not loaded by the OpenCode package host.

Magpie Agent packages can be discovered in Magpie's installed package folder or approved CC Switch Provider packages. Their synchronous and Promise-returning `connect`/`own` exports run in a bounded QuickJS context. The connector currently supports JSON configuration paths under the user's home directory, preview, guarded Apply and rollback. It does not implement all Agent startup, launch, Library, WSL, aliases, or settings behavior. Search APIs support API keys, URLs, page reads, and explicitly selected accounts belonging to the same plugin Provider.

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
