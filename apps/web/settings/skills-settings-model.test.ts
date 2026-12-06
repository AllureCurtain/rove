import { describe, expect, it } from "vitest";

import {
  parseSkillBundle,
  parseSkillMarkdown,
  parseSnapshotResources,
  skillBundleFromDraft,
  skillDraftFromBundle,
  validateResourcePath,
  type SkillBundle,
} from "./skills-settings-model";

const bundle: SkillBundle = {
  name: "safe-review",
  description: "Review safely: retain exact evidence.",
  title: "Safe review",
  version: "1.2.0",
  tags: ["review", "safety"],
  references: ["references/checklist.md"],
  body: "# Steps\n\nInspect the diff.",
  resources: [
    {
      path: "references/checklist.md",
      content: "- [ ] Inspect evidence\n",
      media_type: "text/markdown",
    },
  ],
};

describe("skills-settings-model", () => {
  it("round-trips a JSON bundle and editable resources without dropping text", () => {
    const parsed = parseSkillBundle(JSON.stringify(bundle));
    expect(parsed).toEqual(bundle);
    expect(skillBundleFromDraft(skillDraftFromBundle(parsed))).toEqual(bundle);
  });

  it("accepts the actual generated envelope shape without retaining its format field", () => {
    const generated = {
      format: "rove-skill-bundle-v1",
      name: bundle.name,
      description: bundle.description,
      version: "1.0.0",
      body: bundle.body,
      resources: bundle.resources,
    };
    const parsed = parseSkillBundle(JSON.stringify(generated));
    expect(parsed).toEqual({
      name: bundle.name,
      description: bundle.description,
      version: "1.0.0",
      tags: [],
      references: [],
      body: bundle.body,
      resources: bundle.resources,
    });
    expect(parsed).not.toHaveProperty("format");
    for (const format of ["rove-skill-bundle-v2", "ROVE-SKILL-BUNDLE-V1", 1, null]) {
      expect(() => parseSkillBundle(JSON.stringify({ ...generated, format }))).toThrow(
        "format must be rove-skill-bundle-v1",
      );
    }
    expect(() =>
      parseSkillBundle(JSON.stringify({ ...generated, execute: true })),
    ).toThrow("unsupported field(s): execute");
  });

  it("parses standard restricted SKILL.md metadata and preserves the body", () => {
    const parsed = parseSkillMarkdown(`---\r
name: "safe-review"\r
description: 'Review safely: retain exact evidence.'\r
title: "Safe review"\r
version: 1.2.0\r
tags: [review, safety]\r
references: [references/checklist.md]\r
---\r
\r
# Steps\r
\r
Inspect the diff.\r
`);
    expect(parsed).toEqual({ ...bundle, resources: [] });
  });

  it("refuses unknown trust fields and unsupported YAML features", () => {
    expect(() =>
      parseSkillMarkdown("---\nname: review\ndescription: Review\ntrusted: true\n---\nbody"),
    ).toThrow("unsupported metadata key trusted");
    expect(() =>
      parseSkillMarkdown("---\nname: review\ndescription: &alias Review\n---\nbody"),
    ).toThrow("unsupported YAML feature");
    expect(() => parseSkillBundle('{"name":"review","execute":true}')).toThrow(
      "unsupported field(s): execute",
    );
  });

  it("rejects physical, escaping, and non-portable resource paths", () => {
    expect(validateResourcePath("references/checklist.md")).toBeNull();
    expect(validateResourcePath("../outside.md")).toContain("not allowed");
    expect(validateResourcePath("/tmp/reference.md")).toContain("relative logical path");
    expect(validateResourcePath("C:/reference.md")).toContain("relative logical path");
    expect(validateResourcePath("references\\reference.md")).toContain("portable");
  });

  it("enforces UTF-8 byte bounds rather than counting only JavaScript characters", () => {
    expect(() =>
      skillBundleFromDraft({
        ...skillDraftFromBundle(bundle),
        body: "🙂".repeat(14 * 1024 + 1),
      }),
    ).toThrow("57,344-byte UTF-8 limit");
  });

  it("decodes exact frozen resources and rejects malformed history explicitly", () => {
    expect(
      parseSnapshotResources(JSON.stringify([
        {
          skill: "workspace:safe-review",
          binding_reason: "explicit attachment",
          path: "references/frozen.md",
          content: "FROZEN\n🙂",
          content_hash: "hash-frozen",
        },
      ])),
    ).toEqual([
      {
        path: "references/frozen.md",
        content: "FROZEN\n🙂",
        content_hash: "hash-frozen",
        media_type: undefined,
      },
    ]);
    expect(() => parseSnapshotResources("not-json")).toThrow("invalid resource JSON");
    expect(() => parseSnapshotResources("{}")).toThrow("must be an array");
  });
});
