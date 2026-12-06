"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { useCopy } from "../copy/CopyProvider";
import { RichText } from "../product-v2/RichText";
import {
  createWorkbenchApiClient,
  type WorkbenchKnowledgeLinkWindow,
  type WorkbenchKnowledgePageResponse,
} from "../product/product-client";
import { InspectorEmpty } from "./InspectorEmpty";

export interface WikiPagePaneProps {
  workspaceId: string;
  pageId: string;
  onOpenPage: (pageId: string) => void;
  onOpenSource: (sourceId: string) => void;
}

/** Explicit page-body read with stable outgoing links, backlinks, and sources. */
export function WikiPagePane({
  workspaceId,
  pageId,
  onOpenPage,
  onOpenSource,
}: WikiPagePaneProps) {
  const { t } = useCopy();
  const client = useMemo(() => createWorkbenchApiClient(), []);
  const [response, setResponse] = useState<WorkbenchKnowledgePageResponse | null>(null);
  const [links, setLinks] = useState<WorkbenchKnowledgeLinkWindow | null>(null);
  const [loading, setLoading] = useState(true);
  const [linksLoading, setLinksLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [linkPending, setLinkPending] = useState<string | null>(null);
  const generationRef = useRef(0);

  const load = useCallback(async () => {
    const generation = ++generationRef.current;
    setLoading(true);
    setError(null);
    try {
      const next = await client.getKnowledgePage(workspaceId, pageId);
      if (generation !== generationRef.current) return;
      if (next.page.page_id !== pageId) {
        throw new Error(t("knowledge.page.mismatchError"));
      }
      setResponse(next);
      setLinks(next.links);
    } catch (caught) {
      if (generation === generationRef.current) {
        setError(errorMessage(caught, t("knowledge.page.loadErrorFallback")));
      }
    } finally {
      if (generation === generationRef.current) setLoading(false);
    }
  }, [client, pageId, t, workspaceId]);

  useEffect(() => {
    setResponse(null);
    setLinks(null);
    setLinksLoading(false);
    setLinkPending(null);
    void load();
    return () => {
      generationRef.current += 1;
    };
  }, [load, pageId, workspaceId]);

  async function openOutgoing(targetKey: string): Promise<void> {
    if (linkPending !== null) return;
    const generation = generationRef.current;
    setLinkPending(targetKey);
    setError(null);
    try {
      // The public read route takes a stable page id. Resolve a link's stable
      // key through the bounded page catalog rather than inventing a URL route.
      const catalog = await client.listKnowledgePages(workspaceId, { limit: 200 });
      if (generation !== generationRef.current) return;
      const target = catalog.pages.find((entry) =>
        entry.page.key === targetKey || entry.page.page_id === targetKey
      );
      if (!target) {
        throw new Error(t("knowledge.page.linkedMissingError", { target: targetKey }));
      }
      onOpenPage(target.page.page_id);
    } catch (caught) {
      if (generation === generationRef.current) {
        setError(errorMessage(caught, t("knowledge.page.loadErrorFallback")));
      }
    } finally {
      if (generation === generationRef.current) setLinkPending(null);
    }
  }

  async function loadMoreLinks(): Promise<void> {
    if (!response || !links || linksLoading) return;
    const generation = generationRef.current;
    setLinksLoading(true);
    setError(null);
    try {
      const next = await client.getKnowledgePageLinks(workspaceId, pageId, {
        ...(links.next_outgoing ? { outgoing_after: links.next_outgoing } : {}),
        ...(links.next_unresolved_outgoing
          ? { unresolved_outgoing_after: links.next_unresolved_outgoing }
          : {}),
        ...(links.next_backlink ? { backlinks_after: links.next_backlink } : {}),
        limit: 128,
      });
      if (generation !== generationRef.current) return;
      if (next.page_id !== pageId || next.page_key !== response.page.key) {
        throw new Error(t("knowledge.page.linkMismatchError"));
      }
      setLinks((current) => current ? mergeLinkWindows(current, next.links) : next.links);
    } catch (caught) {
      if (generation === generationRef.current) {
        setError(errorMessage(caught, t("knowledge.page.loadErrorFallback")));
      }
    } finally {
      if (generation === generationRef.current) setLinksLoading(false);
    }
  }

  const page = response?.page ?? null;
  const linkWindow = links ?? response?.links ?? null;
  const outgoing = linkWindow?.outgoing ?? response?.outgoing ?? [];
  const unresolvedOutgoing =
    linkWindow?.unresolved_outgoing ?? response?.unresolved_outgoing ?? [];
  const backlinks = linkWindow?.backlinks ?? response?.backlinks ?? [];
  const hasMoreLinks = Boolean(
    linkWindow && (
      linkWindow.outgoing_has_more ||
      linkWindow.unresolved_outgoing_has_more ||
      linkWindow.backlinks_has_more
    ),
  );
  const canLoadMore = hasMoreLinks && Boolean(
    linkWindow?.next_outgoing ??
    linkWindow?.next_unresolved_outgoing ??
    linkWindow?.next_backlink,
  );
  return (
    <section
      className="inspector-section wiki-page"
      aria-label={t("knowledge.page.ariaLabel")}
      aria-busy={loading}
    >
      <div className="inspector-section__heading">
        <h3>{page?.title || t("knowledge.page.defaultTitle")}</h3>
        <button type="button" className="ghost" disabled={loading} onClick={() => void load()}>
          {loading ? t("knowledge.page.refreshing") : t("knowledge.page.refresh")}
        </button>
      </div>
      {error ? <p className="inspector-empty-line" role="alert">{error}</p> : null}
      {loading && !response ? <p role="status">{t("knowledge.page.loadingStatus")}</p> : null}
      {!loading && !response && !error ? (
        <InspectorEmpty
          title={t("knowledge.page.unavailableTitle")}
          body={t("knowledge.page.unavailableBody")}
        />
      ) : null}
      {page ? (
        <>
          <p className="lede">{page.summary}</p>
          <dl className="inspector-facts wiki-page__metadata">
            <div><dt>{t("knowledge.page.keyLabel")}</dt><dd><code>{page.key}</code></dd></div>
            <div><dt>{t("knowledge.page.pathLabel")}</dt><dd><code>{page.path}</code></dd></div>
            <div><dt>{t("knowledge.page.sectionLabel")}</dt><dd>{page.section}</dd></div>
            <div><dt>{t("knowledge.page.revisionLabel")}</dt><dd>{page.revision}</dd></div>
            <div><dt>{t("knowledge.page.updatedLabel")}</dt><dd>{page.updated_at}</dd></div>
          </dl>
          {page.tags.length > 0 ? (
            <ul className="wiki-page__tags" aria-label={t("knowledge.page.tagsAriaLabel")}>
              {page.tags.map((tag) => <li key={tag}>{tag}</li>)}
            </ul>
          ) : null}
          <article className="wiki-page__body">
            <div className="wiki-page__markdown">
              <RichText content={page.body_markdown} />
            </div>
          </article>

          {linkWindow?.partial ? (
            <p className="wiki-page__partial" role="note">
              {t("knowledge.page.partialNote")}
            </p>
          ) : null}
          <WikiLinkList
            title={t("knowledge.page.outgoingTitle")}
            emptyText={t("knowledge.page.outgoingEmpty")}
            links={outgoing.map((link) => ({
              id: `${link.source_key}:${link.target_key}`,
              label: link.target_key,
              value: link.target_key,
            }))}
            pending={linkPending}
            openingLabel={t("knowledge.page.openingLink")}
            onOpen={(value) => void openOutgoing(value)}
          />
          <UnresolvedWikiLinks links={unresolvedOutgoing} t={t} />
          <WikiLinkList
            title={t("knowledge.page.backlinksTitle")}
            emptyText={t("knowledge.page.backlinksEmpty")}
            links={backlinks.map((link) => ({
              id: `${link.target_key}:${link.source_page_id}`,
              label: link.source_key,
              value: link.source_page_id,
            }))}
            pending={linkPending}
            openingLabel={t("knowledge.page.openingLink")}
            onOpen={onOpenPage}
          />
          {canLoadMore ? (
            <button
              type="button"
              className="secondary wiki-page__load-more"
              disabled={linksLoading}
              onClick={() => void loadMoreLinks()}
            >
              {linksLoading ? t("knowledge.page.loadingMoreLinks") : t("knowledge.page.loadMoreLinks")}
            </button>
          ) : null}

          <section className="wiki-page__sources" aria-label={t("knowledge.page.sourcesAriaLabel")}>
            <h4>{t("knowledge.page.sourcesTitle")}</h4>
            {page.source_ids.length === 0 ? <p>{t("knowledge.page.sourcesEmpty")}</p> : null}
            <div className="wiki-page__evidence">
              {page.source_ids.map((sourceId) => (
                <button
                  type="button"
                  className="wiki-page__evidence-link"
                  key={sourceId}
                  onClick={() => onOpenSource(sourceId)}
                >
                  {sourceId}
                </button>
              ))}
            </div>
          </section>

          {Object.keys(page.metadata).length > 0 ? (
            <dl className="inspector-facts wiki-page__custom-metadata">
              {Object.entries(page.metadata).map(([key, value]) => (
                <div key={key}><dt>{key}</dt><dd>{value}</dd></div>
              ))}
            </dl>
          ) : null}
        </>
      ) : null}
    </section>
  );
}

function WikiLinkList({
  title,
  emptyText,
  links,
  pending,
  openingLabel,
  onOpen,
}: {
  title: string;
  emptyText: string;
  links: readonly { id: string; label: string; value: string }[];
  pending: string | null;
  openingLabel: string;
  onOpen: (value: string) => void;
}) {
  return (
    <section className="wiki-page__links" aria-label={title}>
      <h4>{title}</h4>
      {links.length === 0 ? <p>{emptyText}</p> : null}
      <div className="wiki-page__evidence">
        {links.map((link) => (
          <button
            type="button"
            className="wiki-page__evidence-link"
            key={link.id}
            disabled={pending !== null}
            onClick={() => onOpen(link.value)}
          >
            {pending === link.value ? openingLabel : link.label}
          </button>
        ))}
      </div>
    </section>
  );
}

function UnresolvedWikiLinks({
  links,
  t,
}: {
  links: WorkbenchKnowledgeLinkWindow["unresolved_outgoing"];
  t: (key: string, params?: Record<string, string | number>) => string;
}) {
  return (
    <section
      className="wiki-page__links wiki-page__unresolved"
      aria-label={t("knowledge.page.unresolvedAriaLabel")}
    >
      <h4>{t("knowledge.page.unresolvedTitle")}</h4>
      {links.length === 0 ? <p>{t("knowledge.page.unresolvedEmpty")}</p> : null}
      <div className="wiki-page__evidence">
        {links.map((link) => (
          <span
            className="wiki-page__evidence-link wiki-page__pending-link"
            data-pending="true"
            key={`${link.source_key}:${link.target_key}`}
          >
            {t("knowledge.page.unresolvedBadge", { target: link.target_key })}
          </span>
        ))}
      </div>
    </section>
  );
}

function mergeLinkWindows(
  current: WorkbenchKnowledgeLinkWindow,
  next: WorkbenchKnowledgeLinkWindow,
): WorkbenchKnowledgeLinkWindow {
  return {
    outgoing: mergeUnique(
      current.outgoing,
      next.outgoing,
      (link) => `${link.source_page_id}:${link.source_key}:${link.target_key}`,
    ),
    unresolved_outgoing: mergeUnique(
      current.unresolved_outgoing,
      next.unresolved_outgoing,
      (link) => `${link.source_page_id}:${link.source_key}:${link.target_key}`,
    ),
    backlinks: mergeUnique(
      current.backlinks,
      next.backlinks,
      (link) => `${link.target_key}:${link.source_page_id}:${link.source_key}`,
    ),
    outgoing_has_more: next.outgoing_has_more,
    unresolved_outgoing_has_more: next.unresolved_outgoing_has_more,
    backlinks_has_more: next.backlinks_has_more,
    next_outgoing: next.next_outgoing,
    next_unresolved_outgoing: next.next_unresolved_outgoing,
    next_backlink: next.next_backlink,
    partial: next.partial,
  };
}

function mergeUnique<T>(
  current: readonly T[],
  next: readonly T[],
  key: (item: T) => string,
): T[] {
  const merged = new Map<string, T>();
  for (const item of [...current, ...next]) merged.set(key(item), item);
  return [...merged.values()];
}

function errorMessage(caught: unknown, fallback: string): string {
  return caught instanceof Error ? caught.message : fallback;
}
