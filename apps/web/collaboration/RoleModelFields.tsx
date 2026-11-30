"use client";

import { ReloadIcon } from "@radix-ui/react-icons";
import { useEffect, useId, useMemo, useState } from "react";

import {
  collaborationErrorMessage,
} from "../product/collaboration-client";
import {
  createProductApiClient,
} from "../product/product-client";
import type {
  ProductProviderProfile,
  ProductModelDescriptor,
} from "../product/product-api-types";
import { mergeRoleModelIds } from "./model";

type ProfilesState =
  | { status: "loading" }
  | { status: "ready"; profiles: ProductProviderProfile[] }
  | { status: "error"; message: string };

type ModelsState =
  | { status: "idle" }
  | { status: "loading"; profileId: string }
  | {
      status: "ready";
      profileId: string;
      models: ProductModelDescriptor[];
      defaultModel?: string | null;
    }
  | { status: "error"; profileId: string; message: string };

const MANUAL_PROFILE = "__manual_profile__";

/**
 * Real provider-profile/model inventory for a role. The model field remains an
 * editable input with a datalist so a slow or failed inventory never blocks
 * saving, and an existing role's profile/model are always echoed even when the
 * current catalog no longer lists them.
 */
export function RoleModelFields({
  profileId,
  model,
  disabled,
  onProfileChange,
  onModelChange,
}: {
  profileId: string;
  model: string;
  disabled: boolean;
  onProfileChange: (profileId: string) => void;
  onModelChange: (model: string) => void;
}) {
  const client = useMemo(() => createProductApiClient(), []);
  const idPrefix = useId();
  const selectId = `${idPrefix}-profile-select`;
  const manualId = `${idPrefix}-profile-manual`;
  const modelId = `${idPrefix}-model`;
  const listId = `${idPrefix}-model-options`;
  const [profilesState, setProfilesState] = useState<ProfilesState>({
    status: "loading",
  });
  const [profilesNonce, setProfilesNonce] = useState(0);
  const [modelsState, setModelsState] = useState<ModelsState>({ status: "idle" });
  const [modelsNonce, setModelsNonce] = useState(0);
  const [manualProfile, setManualProfile] = useState(false);

  useEffect(() => {
    let disposed = false;
    setProfilesState({ status: "loading" });
    client
      .listProviderProfiles()
      .then((response) => {
        if (!disposed) {
          setProfilesState({ status: "ready", profiles: response.provider_profiles });
        }
      })
      .catch((error: unknown) => {
        if (!disposed) {
          setProfilesState({
            status: "error",
            message: collaborationErrorMessage(error),
          });
        }
      });
    return () => {
      disposed = true;
    };
  }, [client, profilesNonce]);

  useEffect(() => {
    if (manualProfile || !profileId.trim()) {
      setModelsState({ status: "idle" });
      return;
    }
    let disposed = false;
    const requestedProfile = profileId;
    setModelsState({ status: "loading", profileId: requestedProfile });
    client
      .listProviderModels(requestedProfile)
      .then((response) => {
        if (!disposed) {
          setModelsState({
            status: "ready",
            profileId: requestedProfile,
            models: response.models,
            defaultModel: response.default_model,
          });
        }
      })
      .catch((error: unknown) => {
        if (!disposed) {
          setModelsState({
            status: "error",
            profileId: requestedProfile,
            message: collaborationErrorMessage(error),
          });
        }
      });
    return () => {
      disposed = true;
    };
  }, [client, profileId, modelsNonce, manualProfile]);

  const profiles =
    profilesState.status === "ready" ? profilesState.profiles : [];
  const selectedProfile = profiles.find((profile) => profile.id === profileId);
  const profileKnown = !profileId || Boolean(selectedProfile);
  const inventoryModels =
    modelsState.status === "ready" && modelsState.profileId === profileId
      ? modelsState.models
      : [];
  const defaultModel =
    modelsState.status === "ready" && modelsState.profileId === profileId
      ? modelsState.defaultModel
      : selectedProfile?.default_model;
  const modelIds = mergeRoleModelIds(
    inventoryModels.map((item) => item.id),
    selectedProfile?.selected_models ?? [],
    defaultModel ? [defaultModel] : [],
    [model],
  );
  const modelsLoading =
    modelsState.status === "loading" && modelsState.profileId === profileId;
  const modelsError =
    modelsState.status === "error" && modelsState.profileId === profileId
      ? modelsState.message
      : null;

  function selectProfile(next: string) {
    if (next === MANUAL_PROFILE) {
      setManualProfile(true);
      return;
    }
    setManualProfile(false);
    onProfileChange(next);
    // A model id belongs to a profile; never carry one across a profile switch.
    onModelChange("");
  }

  return (
    <div className="collaboration-model-fields">
      <div className="collaboration-field-grid">
        <div className="collaboration-field">
          <label htmlFor={selectId}>Provider profile（可选）</label>
          <select
            id={selectId}
            value={manualProfile ? MANUAL_PROFILE : profileId}
            onChange={(event) => selectProfile(event.target.value)}
            disabled={disabled}
          >
            <option value="">继承主模型 / 不指定 profile</option>
            {profiles.map((profile) => (
              <option key={profile.id} value={profile.id}>
                {profile.label} · {profile.provider_type}
              </option>
            ))}
            {!profileKnown ? (
              <option value={profileId}>
                {profileId}（当前保存，不在 profile 清单中）
              </option>
            ) : null}
            <option value={MANUAL_PROFILE}>手动输入 profile ID…</option>
          </select>
          {profilesState.status === "loading" ? (
            <small role="status">正在读取 provider profiles…</small>
          ) : null}
          {profilesState.status === "error" ? (
            <span className="collaboration-model-error" role="alert">
              <small>Profile 清单加载失败：{profilesState.message}</small>
              <button
                type="button"
                className="ghost"
                onClick={() => setProfilesNonce((value) => value + 1)}
                disabled={disabled}
              >
                <ReloadIcon aria-hidden="true" /> 重试
              </button>
            </span>
          ) : null}
          {manualProfile ? (
            <span className="collaboration-manual-profile">
              <label htmlFor={manualId}>手动 Profile ID</label>
              <input
                id={manualId}
                value={profileId}
                onChange={(event) => onProfileChange(event.target.value)}
                disabled={disabled}
                placeholder="输入 provider profile ULID"
                autoComplete="off"
              />
              <small>手动输入不会清除已填写的模型 ID。</small>
            </span>
          ) : null}
        </div>

        <div className="collaboration-field">
          <label htmlFor={modelId}>模型 ID（可选）</label>
          <span className="collaboration-model-input">
            <input
              id={modelId}
              list={listId}
              value={model}
              onChange={(event) => onModelChange(event.target.value)}
              disabled={disabled}
              placeholder="留空继承主模型"
              autoComplete="off"
              spellCheck={false}
            />
            <button
              type="button"
              className="secondary"
              onClick={() => onModelChange("")}
              disabled={disabled || !model}
              title="清除模型覆盖并继承主模型"
            >
              继承主模型
            </button>
          </span>
          <datalist id={listId}>
            {modelIds.map((modelIdOption) => (
              <option key={modelIdOption} value={modelIdOption} />
            ))}
          </datalist>
          {modelsLoading ? (
            <small role="status">正在读取模型清单；仍可直接输入模型 ID。</small>
          ) : null}
          {modelsError ? (
            <span className="collaboration-model-error" role="alert">
              <small>模型清单加载失败：{modelsError}。可重试或直接手动输入。</small>
              <button
                type="button"
                className="ghost"
                onClick={() => setModelsNonce((value) => value + 1)}
                disabled={disabled || !profileId || manualProfile}
              >
                <ReloadIcon aria-hidden="true" /> 重试模型
              </button>
            </span>
          ) : null}
          {!modelsLoading && !modelsError ? (
            <small>
              {defaultModel
                ? `默认模型：${defaultModel}。留空则继承主模型/profile 默认配置。`
                : "可搜索或直接输入模型 ID；留空继承主模型。"}
            </small>
          ) : null}
        </div>
      </div>
    </div>
  );
}
