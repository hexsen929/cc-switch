import { describe, expect, it } from "vitest";
import {
  magpiePagePluginId,
  magpiePageTitle,
  magpiePageView,
  parseView,
} from "@/lib/navigation";

describe("Magpie Page navigation", () => {
  it("round-trips a plugin route through persisted view parsing", () => {
    const view = magpiePageView("example-plugin_2");
    expect(parseView(view)).toBe(view);
    expect(magpiePagePluginId(view)).toBe("example-plugin_2");
  });

  it("rejects invalid plugin route identifiers", () => {
    expect(parseView("magpiePage:../outside")).toBeNull();
    expect(() => magpiePageView("UpperCase")).toThrow();
  });

  it("chooses localized titles by exact locale, base language, then default", () => {
    const page = {
      title: "Default",
      titles: { zh: "中文", "zh-TW": "繁體中文", ja: "日本語" },
    };
    expect(magpiePageTitle(page, "zh-TW")).toBe("繁體中文");
    expect(magpiePageTitle(page, "zh-CN")).toBe("中文");
    expect(magpiePageTitle(page, "de-DE")).toBe("Default");
  });
});
