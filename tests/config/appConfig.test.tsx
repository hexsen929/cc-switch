import { describe, expect, it } from "vitest";
import {
  orderAppIds,
  isAdditiveAppId,
  isPiFamilyApp,
  SKILLS_APP_IDS,
  MCP_APP_IDS,
  isProxyAppId,
  isModeAppId,
  isStackAppId,
  usesEditorView,
  isAppManaged,
  resolveFeatureApp,
  resolveVisibleApps,
} from "@/config/appConfig";
import { APP_IDS, APP_IDS_WITH } from "@/config/appSpecs";
import { APP_PROFILE_SCOPE } from "@/components/profiles/scope";
import { promptAppOf } from "@/lib/query/prompts";
import { promptFileName } from "@/components/prompts/promptUtils";

describe("appConfig provider lifecycle", () => {
  it.each([
    "opencode",
    "openclaw",
    "hermes",
    "pi",
    "mcode",
    "kimi",
    "dsh",
    "omp",
    "copilot",
    "workbuddy",
    "qoder",
  ])("classifies %s as additive", (appId) => {
    expect(isAdditiveAppId(appId)).toBe(true);
  });

  it.each(["claude", "claude-desktop", "codex", "gemini", "grokbuild"])(
    "does not classify %s as additive",
    (appId) => {
      expect(isAdditiveAppId(appId)).toBe(false);
    },
  );
});

// Antigravity keeps native configuration while supporting the CCS router and stack.
describe("Antigravity capabilities", () => {
  it("supports skills and MCP with direct, route and stack provider switching", () => {
    expect(SKILLS_APP_IDS).toContain("agy");
    expect(MCP_APP_IDS).toContain("agy");
    expect(isAdditiveAppId("agy")).toBe(false);
    expect(isProxyAppId("agy")).toBe(true);
    expect(isModeAppId("agy")).toBe(true);
    expect(isStackAppId("agy")).toBe(true);
    expect(usesEditorView("agy")).toBe(true);
    expect(APP_PROFILE_SCOPE.agy).toBeUndefined();
    expect(APP_IDS_WITH.prompts).toContain("agy");
    expect(promptAppOf("agy")).toBe("agy");
    expect(promptFileName("agy")).toBe("AGENTS.md");
  });
});

describe("Qoder capabilities", () => {
  it("keeps native resources additive without enabling fork routing or Profiles", () => {
    expect(isAdditiveAppId("qoder")).toBe(true);
    expect(SKILLS_APP_IDS).toContain("qoder");
    expect(MCP_APP_IDS).toContain("qoder");
    expect(APP_IDS_WITH.prompts).toContain("qoder");
    expect(promptAppOf("qoder")).toBe("qoder");
    expect(promptFileName("qoder")).toBe("AGENTS.md");
    expect(isProxyAppId("qoder")).toBe(false);
    expect(isModeAppId("qoder")).toBe(false);
    expect(isStackAppId("qoder")).toBe(false);
    expect(APP_PROFILE_SCOPE.qoder).toBeUndefined();
  });
});

// Kimi keeps its own additive catalog and native authentication; global resources remain available.
describe("Kimi Code capabilities", () => {
  it("supports native global resources without enabling fork proxy or Profile modes", () => {
    expect(isAdditiveAppId("kimi")).toBe(true);
    expect(SKILLS_APP_IDS).toContain("kimi");
    expect(MCP_APP_IDS).toContain("kimi");
    expect(APP_IDS_WITH.prompts).toContain("kimi");
    expect(promptAppOf("kimi")).toBe("kimi");
    expect(promptFileName("kimi")).toBe("AGENTS.md");
    expect(isProxyAppId("kimi")).toBe(false);
    expect(isModeAppId("kimi")).toBe(false);
    expect(isStackAppId("kimi")).toBe(false);
    expect(usesEditorView("kimi")).toBe(false);
    expect(APP_PROFILE_SCOPE.kimi).toBeUndefined();
  });
});

// Oh My Pi shares Pi's catalog UI, but keeps independent native files and capability boundaries.
describe("Oh My Pi capabilities", () => {
  it("supports native global resources without enabling proxy, Stack, or Profile modes", () => {
    expect(isPiFamilyApp("omp")).toBe(true);
    expect(isPiFamilyApp("pi")).toBe(true);
    expect(isPiFamilyApp("kimi")).toBe(false);
    expect(isAdditiveAppId("omp")).toBe(true);
    expect(SKILLS_APP_IDS).toContain("omp");
    expect(MCP_APP_IDS).toContain("omp");
    expect(APP_IDS_WITH.prompts).toContain("omp");
    expect(promptAppOf("omp")).toBe("omp");
    expect(promptFileName("omp")).toBe("AGENTS.md");
    expect(isProxyAppId("omp")).toBe(false);
    expect(isModeAppId("omp")).toBe(false);
    expect(isStackAppId("omp")).toBe(false);
    expect(usesEditorView("omp")).toBe(false);
    expect(APP_PROFILE_SCOPE.omp).toBeUndefined();
  });
});

describe("DeepSeek Harness capabilities", () => {
  it("keeps native resources additive without enabling fork routing modes", () => {
    expect(isAdditiveAppId("dsh")).toBe(true);
    expect(isPiFamilyApp("dsh")).toBe(false);
    expect(SKILLS_APP_IDS).toContain("dsh");
    expect(MCP_APP_IDS).toContain("dsh");
    expect(APP_IDS_WITH.prompts).toContain("dsh");
    expect(promptAppOf("dsh")).toBe("dsh");
    expect(promptFileName("dsh")).toBe("AGENTS.md");
    expect(isProxyAppId("dsh")).toBe(false);
    expect(isModeAppId("dsh")).toBe(false);
    expect(isStackAppId("dsh")).toBe(false);
    expect(usesEditorView("dsh")).toBe(false);
    expect(APP_PROFILE_SCOPE.dsh).toBeUndefined();
  });
});

// WorkBuddy manages providers, prompts, MCP (~/.workbuddy/mcp.json) and Skills
// (~/.workbuddy/skills) but has no local proxy.
describe("WorkBuddy capabilities", () => {
  it("is additive with MCP and Skills but without the local proxy", () => {
    expect(isAdditiveAppId("workbuddy")).toBe(true);
    expect(SKILLS_APP_IDS).toContain("workbuddy");
    expect((MCP_APP_IDS as string[]).includes("workbuddy")).toBe(true);
    expect(isProxyAppId("workbuddy")).toBe(false);
  });
});
describe("orderAppIds", () => {
  it("falls back to the default order when nothing is saved", () => {
    expect(orderAppIds(undefined)).toEqual(APP_IDS);
    expect(orderAppIds([])).toEqual(APP_IDS);
  });

  it("keeps the saved order and drops unknown or repeated ids", () => {
    const saved = [...APP_IDS].reverse();
    expect(orderAppIds(["future-app", ...saved, "claude"])).toEqual(saved);
  });

  it("puts an app missing from the saved order after its default predecessor", () => {
    const saved = APP_IDS.filter((app) => app !== "kimi");
    const [first, ...rest] = saved;
    // 把 mcode（kimi 默认的前一个）挪到最后，kimi 应跟着它
    const moved = [first, ...rest.filter((app) => app !== "mcode"), "mcode"];
    expect(orderAppIds(moved)).toEqual([...moved, "kimi"]);
    expect(orderAppIds(APP_IDS.filter((app) => app !== "claude"))[0]).toBe(
      "claude",
    );
  });

  it("inserts newly managed DSH after Kimi without discarding the saved order", () => {
    const saved = APP_IDS.filter((app) => app !== "dsh");
    const result = orderAppIds(saved);
    expect(result.filter((app) => app !== "dsh")).toEqual(saved);
    expect(result.indexOf("dsh")).toBe(result.indexOf("kimi") + 1);
  });

  it("uses page-specific defaults without changing the shared default order", () => {
    const defaults = [...APP_IDS].reverse();
    expect(orderAppIds(undefined, defaults)).toEqual(defaults);
    expect(orderAppIds([], defaults)).toEqual(defaults);
    const [first, ...rest] = defaults;
    expect(orderAppIds(rest, defaults)).toEqual([first, ...rest]);
    expect(orderAppIds(undefined)).toEqual(APP_IDS);
  });
});

describe("resolveVisibleApps", () => {
  it("shows and manages every app until a list is written", () => {
    for (const settings of [undefined, null, {}]) {
      const visible = resolveVisibleApps(settings);
      expect(APP_IDS.every((app) => visible[app])).toBe(true);
      expect(APP_IDS.every((app) => isAppManaged(settings, app))).toBe(true);
    }
  });

  it("shows only apps that are enabled and not hidden from the sidebar", () => {
    const settings = {
      managedApps: ["claude", "codex", "gemini"],
      visibleApps: { ...resolveVisibleApps(undefined), gemini: false },
    };
    const visible = resolveVisibleApps(settings);
    expect(APP_IDS.filter((app) => visible[app])).toEqual(["claude", "codex"]);
    // 隐藏不等于停用：Gemini 还归 CC Switch 管，后来新增、不在名单里的应用则不管
    expect(isAppManaged(settings, "gemini")).toBe(true);
    expect(isAppManaged(settings, "qoder")).toBe(false);
  });
});

describe("resolveFeatureApp", () => {
  const promptApps = APP_IDS_WITH.prompts;
  const all = resolveVisibleApps(undefined);

  it("lets Claude Desktop use Claude Code's content while Claude Code is enabled", () => {
    // sharedFeatureAppOf("claude-desktop") 是 "claude"：没有名单、或只是从侧栏隐藏，都照旧借用
    expect(resolveFeatureApp(undefined, ["claude", "claude"], promptApps)).toBe(
      "claude",
    );
    const hidden = { visibleApps: { ...all, claude: false } };
    expect(resolveFeatureApp(hidden, ["claude", "claude"], promptApps)).toBe(
      "claude",
    );
  });

  it("moves to the first shown app once Claude Code is disabled", () => {
    const settings = {
      managedApps: ["claude-desktop", "gemini", "codex"],
      visibleApps: { ...all, gemini: false },
      appOrder: ["claude-desktop", "gemini", "codex"],
    };
    // Gemini 排在前面但从侧栏隐藏了，落到 Codex
    expect(resolveFeatureApp(settings, ["claude", "claude"], promptApps)).toBe(
      "codex",
    );
    // 选中的应用自己有这项功能时不受影响
    expect(resolveFeatureApp(settings, ["codex", "claude"], promptApps)).toBe(
      "codex",
    );
  });

  it("falls back to Claude Code for an app without the feature, and to null when nothing is left", () => {
    expect(
      resolveFeatureApp(undefined, ["openclaw", "claude"], promptApps),
    ).toBe("claude");
    const onlyDesktop = { managedApps: ["claude-desktop", "openclaw"] };
    expect(
      resolveFeatureApp(onlyDesktop, ["claude", "claude"], promptApps),
    ).toBeNull();
  });
});
