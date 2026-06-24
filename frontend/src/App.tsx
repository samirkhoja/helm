import {
  Suspense,
  lazy,
  useCallback,
  useEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
} from "react";

import "./App.css";
import {
  activateSession,
  bootstrap,
  chooseWorkspace,
  confirmDiscardFileChanges,
  createSession,
  createWorkspaceSession,
  createWorktreeSession,
  ensureWorktreeShellSession,
  killSession,
  resizeSession,
  sendSessionInput,
  updateSessionMode,
} from "./backend";
import { AgentPicker } from "./components/AgentPicker";
import { CommandPalette } from "./components/CommandPalette";
import { EmptySessionState } from "./components/app-shell/EmptySessionState";
import {
  FilesPanel,
  type FilesPanelHandle,
} from "./components/app-shell/FilesPanel";
import { MainHeader } from "./components/app-shell/MainHeader";
import { Sidebar } from "./components/app-shell/Sidebar";
import { UtilityPanel } from "./components/app-shell/UtilityPanel";
import {
  SessionLauncher,
  type SessionLaunchSelection,
} from "./components/SessionLauncher";
import {
  TerminalStage,
  type TerminalStageHandle,
} from "./components/TerminalStage";
import { useDiffPanel } from "./hooks/useDiffPanel";
import { useFileEditorShell } from "./hooks/useFileEditorShell";
import { useFilesPanel } from "./hooks/useFilesPanel";
import { useGlobalCommands } from "./hooks/useGlobalCommands";
import { usePaneLayout } from "./hooks/usePaneLayout";
import { usePeerPanelModel } from "./hooks/usePeerPanelModel";
import { useSessionActivity } from "./hooks/useSessionActivity";
import { useSessionPaths } from "./hooks/useSessionPaths";
import { useWailsEvent } from "./hooks/useWailsEvent";
import type {
  AppSnapshot,
  BootstrapResult,
  PeerStateDTO,
  RepoDTO,
  SessionLifecycleEvent,
  SessionOutputEvent,
  UIStateDTO,
} from "./types";
import {
  defaultAgentId,
  describeSessionLabel,
  describeWorktreeMeta,
  flattenSessions,
  flattenVisibleSessions,
  nextWorktreeDefaults,
  repoVisibleSessions,
  sessionCycleTarget,
  suggestWorktreePath,
  worktreeUtilityShellSession,
  type MenuAction,
  type SessionLauncherState,
  type UtilityPanelTab,
  type WorkspacePickerState,
} from "./utils/appShell";

const splashLogoPath = "/helm-logo.png";
const maxShellOutputHistoryChars = 1_000_000;

type ShellOutputHistory = {
  chunks: string[];
  chars: number;
};

interface UIState {
  snapshot: AppSnapshot | null;
  commandPalette: boolean;
  workspacePicker: WorkspacePickerState | null;
  sessionLauncher: SessionLauncherState | null;
  collapsedRepoKeys: string[];
  notice: string | null;
  launching: boolean;
}

type Action =
  | { type: "setSnapshot"; snapshot: AppSnapshot }
  | { type: "setBootstrap"; result: BootstrapResult }
  | { type: "setNotice"; notice: string | null }
  | { type: "openCommandPalette" }
  | { type: "openWorkspacePicker"; picker: WorkspacePickerState }
  | { type: "openSessionLauncher"; launcher: SessionLauncherState }
  | { type: "closeModals" }
  | { type: "setLaunching"; launching: boolean }
  | { type: "toggleRepo"; repoKey: string };

const initialState: UIState = {
  snapshot: null,
  commandPalette: false,
  workspacePicker: null,
  sessionLauncher: null,
  collapsedRepoKeys: [],
  notice: null,
  launching: false,
};

const LazyFileEditor = lazy(async () => {
  const module = await import("./components/app-shell/FileEditor");
  return { default: module.FileEditor };
});

function findUtilityShellSessionInSnapshot(
  snapshot: AppSnapshot,
  worktreeId: number,
) {
  for (const repo of snapshot.repos) {
    for (const worktree of repo.worktrees) {
      if (worktree.id !== worktreeId) {
        continue;
      }
      return (
        worktree.sessions.find((session) => session.role === "utility-shell") ??
        null
      );
    }
  }
  return null;
}

function reducer(state: UIState, action: Action): UIState {
  switch (action.type) {
    case "setSnapshot": {
      const existingKeys = new Set(
        action.snapshot.repos.map((repo) => repo.persistenceKey),
      );
      return {
        ...state,
        snapshot: action.snapshot,
        collapsedRepoKeys: state.collapsedRepoKeys.filter((key) =>
          existingKeys.has(key),
        ),
      };
    }
    case "setBootstrap": {
      const existingKeys = new Set(
        action.result.snapshot.repos.map((repo) => repo.persistenceKey),
      );
      const collapsedRepoKeys = action.result.uiState.collapsedRepoKeys ?? [];
      return {
        ...state,
        snapshot: action.result.snapshot,
        collapsedRepoKeys: collapsedRepoKeys.filter((key) =>
          existingKeys.has(key),
        ),
        notice: action.result.restoreNotice || state.notice,
      };
    }
    case "setNotice":
      return {
        ...state,
        notice: action.notice,
      };
    case "openCommandPalette":
      return {
        ...state,
        commandPalette: true,
        sessionLauncher: null,
        workspacePicker: null,
      };
    case "openWorkspacePicker":
      return {
        ...state,
        commandPalette: false,
        sessionLauncher: null,
        workspacePicker: action.picker,
      };
    case "openSessionLauncher":
      return {
        ...state,
        commandPalette: false,
        sessionLauncher: action.launcher,
        workspacePicker: null,
      };
    case "closeModals":
      return {
        ...state,
        commandPalette: false,
        sessionLauncher: null,
        workspacePicker: null,
      };
    case "setLaunching":
      return {
        ...state,
        launching: action.launching,
      };
    case "toggleRepo": {
      const isCollapsed = state.collapsedRepoKeys.includes(action.repoKey);
      return {
        ...state,
        collapsedRepoKeys: isCollapsed
          ? state.collapsedRepoKeys.filter((key) => key !== action.repoKey)
          : [...state.collapsedRepoKeys, action.repoKey],
      };
    }
    default:
      return state;
  }
}

function App() {
  const [state, dispatch] = useReducer(reducer, initialState);
  const [uiHydrated, setUIHydrated] = useState(false);
  const [peerState, setPeerState] = useState<PeerStateDTO>({
    peers: [],
    messages: [],
  });
  const terminalRef = useRef<TerminalStageHandle>(null);
  const shellTerminalRef = useRef<TerminalStageHandle>(null);
  const filesPanelRef = useRef<FilesPanelHandle>(null);
  const fallbackActivationRef = useRef(0);
  const shellRequestRef = useRef(0);
  const previousActiveSessionIdRef = useRef<number | null>(null);
  const shellOutputHistoryRef = useRef(
    new Map<number, ShellOutputHistory>(),
  );
  const shellTerminalHydratedSessionRef = useRef<number | null>(null);
  const openShellWorktreeIdsRef = useRef(new Set<number>());
  const [shellRailLoading, setShellRailLoading] = useState(false);
  const [shellRailError, setShellRailError] = useState<string | null>(null);
  const [shellPanelSessionIds, setShellPanelSessionIds] = useState<Set<number>>(
    () => new Set(),
  );

  const setNotice = (notice: string | null) => {
    dispatch({ type: "setNotice", notice });
  };

  const handleError = (error: unknown) => {
    setNotice(String(error));
  };

  const snapshot = state.snapshot;
  const repos = snapshot?.repos ?? [];
  const worktrees = useMemo(
    () => repos.flatMap((repo) => repo.worktrees),
    [repos],
  );
  const sessions = useMemo(() => flattenSessions(repos), [repos]);
  const visibleSessions = useMemo(() => flattenVisibleSessions(repos), [repos]);
  const repoById = useMemo(
    () => new Map(repos.map((repo) => [repo.id, repo])),
    [repos],
  );
  const worktreeById = useMemo(
    () => new Map(worktrees.map((worktree) => [worktree.id, worktree])),
    [worktrees],
  );

  const { handleSessionCwdChange, sessionPaths } = useSessionPaths(
    sessions,
    handleError,
  );
  const sessionActivity = useSessionActivity(visibleSessions);
  const paneLayout = usePaneLayout({
    collapsedRepoKeys: state.collapsedRepoKeys,
    onError: handleError,
    uiHydrated,
  });

  const activeSession =
    visibleSessions.find((session) => session.id === snapshot?.activeSessionId) ??
    null;
  const resolvedActiveSession =
    activeSession ?? visibleSessions[visibleSessions.length - 1] ?? null;
  const activeWorktree =
    (resolvedActiveSession
      ? worktreeById.get(resolvedActiveSession.worktreeId)
      : null) ??
    worktrees.find((worktree) => worktree.id === snapshot?.activeWorktreeId) ??
    null;
  const activeRepo =
    (activeWorktree ? repoById.get(activeWorktree.repoId) : null) ??
    repos.find((repo) => repo.id === snapshot?.activeRepoId) ??
    null;
  const activeSessionId = resolvedActiveSession?.id ?? 0;
  const activeUtilityShellSession = worktreeUtilityShellSession(activeWorktree);
  const activeSessionShellPanelOpen =
    activeSessionId > 0 && shellPanelSessionIds.has(activeSessionId);
  const shellPanelActive =
    activeSessionShellPanelOpen &&
    paneLayout.diffPanelOpen &&
    paneLayout.utilityPanelTab === "shell";
  const visibleSessionIds = useMemo(
    () => new Set(visibleSessions.map((session) => session.id)),
    [visibleSessions],
  );
  const utilityShellSessionIds = useMemo(
    () =>
      new Set(
        sessions
          .filter((session) => session.role === "utility-shell")
          .map((session) => session.id),
      ),
    [sessions],
  );
  const utilityShellSessionByWorktreeId = useMemo(
    () =>
      new Map(
        sessions
          .filter((session) => session.role === "utility-shell")
          .map((session) => [session.worktreeId, session]),
      ),
    [sessions],
  );
  const openShellWorktreeIds = useMemo(() => {
    const ids = new Set<number>();
    for (const session of visibleSessions) {
      if (shellPanelSessionIds.has(session.id)) {
        ids.add(session.worktreeId);
      }
    }
    return ids;
  }, [shellPanelSessionIds, visibleSessions]);
  openShellWorktreeIdsRef.current = openShellWorktreeIds;

  const recordShellOutput = (sessionId: number, data: string) => {
    const retainedData =
      data.length > maxShellOutputHistoryChars
        ? data.slice(-maxShellOutputHistoryChars)
        : data;
    const history = shellOutputHistoryRef.current.get(sessionId) ?? {
      chunks: [],
      chars: 0,
    };

    history.chunks.push(retainedData);
    history.chars += retainedData.length;
    while (
      history.chars > maxShellOutputHistoryChars &&
      history.chunks.length > 1
    ) {
      history.chars -= history.chunks.shift()?.length ?? 0;
    }
    shellOutputHistoryRef.current.set(sessionId, history);
  };

  const hydrateShellTerminal = (sessionId: number) => {
    if (
      shellTerminalHydratedSessionRef.current === sessionId ||
      !shellTerminalRef.current
    ) {
      return;
    }

    const history = shellOutputHistoryRef.current.get(sessionId);
    if (history?.chunks.length) {
      shellTerminalRef.current.writeOutput(sessionId, history.chunks.join(""));
    }
    shellTerminalHydratedSessionRef.current = sessionId;
  };

  const activeSessionLabel = resolvedActiveSession
    ? describeSessionLabel(
        resolvedActiveSession,
        worktreeById.get(resolvedActiveSession.worktreeId) ?? null,
        sessionPaths[resolvedActiveSession.id] ?? null,
      )
    : null;
  const activeWorktreeMeta = describeWorktreeMeta(activeRepo, activeWorktree);
  const availableAgents = snapshot?.availableAgents ?? [];

  const sessionLabelByPeerId = useMemo(() => {
    const labels = new Map<string, string>();
    for (const session of sessions) {
      if (!session.peerId) {
        continue;
      }
      const worktree = worktreeById.get(session.worktreeId) ?? null;
      labels.set(
        session.peerId,
        describeSessionLabel(
          session,
          worktree,
          sessionPaths[session.id] ?? null,
        ).label,
      );
    }
    return labels;
  }, [sessionPaths, sessions, worktreeById]);

  const peerPanel = usePeerPanelModel({
    onError: handleError,
    peerState,
    sessionLabelByPeerId,
    setPeerState,
  });
  const diffPanel = useDiffPanel({
    activeWorktreeId: activeWorktree?.id ?? null,
    enabled:
      paneLayout.diffPanelOpen && paneLayout.utilityPanelTab === "diff",
    onSnapshot: (nextSnapshot) => {
      dispatch({ type: "setSnapshot", snapshot: nextSnapshot });
    },
  });
  const confirmDiscardChanges = useCallback(async () => {
    return await confirmDiscardFileChanges();
  }, []);
  const filesPanel = useFilesPanel({
    activeWorktreeId: activeWorktree?.id ?? null,
    confirmDiscardPrompt: confirmDiscardChanges,
    enabled:
      paneLayout.diffPanelOpen && paneLayout.utilityPanelTab === "files",
  });

  const sidebarRepos = useMemo(() => {
    return repos.map((repo) => ({
      id: repo.id,
      isCollapsed: state.collapsedRepoKeys.includes(repo.persistenceKey),
      name: repo.name,
      persistenceKey: repo.persistenceKey,
      sessions: repoVisibleSessions(repo).map(({ session, worktree }) => {
        const sessionLabel = describeSessionLabel(
          session,
          worktree,
          sessionPaths[session.id] ?? null,
        );
        const sessionMeta = describeWorktreeMeta(repo, worktree);
        return {
          adapterId: session.adapterId,
          fullLabel: sessionLabel.fullLabel,
          id: session.id,
          isActive: session.id === activeSessionId,
          isBusy: sessionActivity.sessionActivity[session.id]?.phase === "busy",
          label: sessionLabel.label,
          metaLabel: sessionMeta.label,
          metaTitle: sessionMeta.fullLabel,
          outstandingPeerCount: session.outstandingPeerCount,
          title: session.label,
        };
      }),
    }));
  }, [
    repos,
    sessionActivity.sessionActivity,
    sessionPaths,
    activeSessionId,
    state.collapsedRepoKeys,
  ]);

  const isBootstrapping = !uiHydrated;
  const fileEditorShell = useFileEditorShell({
    activeRepoName: activeRepo?.name ?? null,
    activeSessionLabel: activeSessionLabel?.label ?? null,
    activeSessionOpen: Boolean(resolvedActiveSession),
    activeWorktreeName: activeWorktree?.name ?? null,
    activeWorktreeMetaFullLabel: activeWorktreeMeta.fullLabel,
    activeWorktreeMetaLabel: activeWorktreeMeta.label,
    filesPanel,
    paneLayout,
    terminalRef,
  });
  const activeFile = fileEditorShell.activeFile;
  const terminalAutoFocusActive =
    !activeFile &&
    !state.commandPalette &&
    !state.workspacePicker &&
    !state.sessionLauncher;

  const setShellPanelOpenForSession = useCallback(
    (sessionId: number, open: boolean) => {
      if (!sessionId) {
        return;
      }

      setShellPanelSessionIds((current) => {
        const next = new Set(current);
        if (open) {
          next.add(sessionId);
        } else {
          next.delete(sessionId);
        }
        return next;
      });
    },
    [],
  );

  const closeUtilityShellForSession = useCallback(
    (sessionId: number) => {
      const session = visibleSessions.find((item) => item.id === sessionId);
      const shellSession = session
        ? (utilityShellSessionByWorktreeId.get(session.worktreeId) ?? null)
        : null;
      if (!session || !shellSession) {
        return;
      }

      const shellStillOpenForWorktree = visibleSessions.some(
        (item) =>
          item.id !== sessionId &&
          item.worktreeId === session.worktreeId &&
          shellPanelSessionIds.has(item.id),
      );
      if (shellStillOpenForWorktree) {
        return;
      }

      shellOutputHistoryRef.current.delete(shellSession.id);
      if (shellTerminalHydratedSessionRef.current === shellSession.id) {
        shellTerminalHydratedSessionRef.current = null;
      }
      void killSession(shellSession.id)
        .then((nextSnapshot) => {
          dispatch({ type: "setSnapshot", snapshot: nextSnapshot });
        })
        .catch((error) => {
          handleError(error);
        });
    },
    [shellPanelSessionIds, utilityShellSessionByWorktreeId, visibleSessions],
  );

  const closeActiveUtilityPanel = useCallback(async () => {
    const closingShellPanel =
      activeSessionId > 0 &&
      paneLayout.diffPanelOpen &&
      paneLayout.utilityPanelTab === "shell";
    const didClose = await fileEditorShell.closeUtilityPanel();
    if (didClose && closingShellPanel) {
      setShellPanelOpenForSession(activeSessionId, false);
      closeUtilityShellForSession(activeSessionId);
    }
    return didClose;
  }, [
    activeSessionId,
    closeUtilityShellForSession,
    fileEditorShell,
    paneLayout.diffPanelOpen,
    paneLayout.utilityPanelTab,
    setShellPanelOpenForSession,
  ]);

  const toggleShellPanelForActiveSession = useCallback(async () => {
    if (!activeSessionId) {
      return false;
    }

    if (activeSessionShellPanelOpen) {
      if (paneLayout.diffPanelOpen && paneLayout.utilityPanelTab === "shell") {
        const didClose = await fileEditorShell.closeUtilityPanel();
        if (!didClose) {
          return false;
        }
      }
      setShellPanelOpenForSession(activeSessionId, false);
      closeUtilityShellForSession(activeSessionId);
      return true;
    }

    if (!(await fileEditorShell.openUtilityPanel("shell"))) {
      return false;
    }
    setShellPanelOpenForSession(activeSessionId, true);
    return true;
  }, [
    activeSessionId,
    activeSessionShellPanelOpen,
    closeUtilityShellForSession,
    fileEditorShell,
    paneLayout.diffPanelOpen,
    paneLayout.utilityPanelTab,
    setShellPanelOpenForSession,
  ]);

  const toggleNonShellUtilityPanel = useCallback(
    async (tab: Exclude<UtilityPanelTab, "shell">) => {
      const didToggle = await fileEditorShell.toggleUtilityPanel(tab);
      if (didToggle && activeSessionId) {
        setShellPanelOpenForSession(activeSessionId, false);
        if (activeSessionShellPanelOpen) {
          closeUtilityShellForSession(activeSessionId);
        }
      }
      return didToggle;
    },
    [
      activeSessionId,
      activeSessionShellPanelOpen,
      closeUtilityShellForSession,
      fileEditorShell,
      setShellPanelOpenForSession,
    ],
  );

  useWailsEvent<[SessionOutputEvent]>("session:output", (payload) => {
    if (visibleSessionIds.has(payload.sessionId)) {
      terminalRef.current?.writeOutput(payload.sessionId, payload.data);
      sessionActivity.handleSessionOutput(payload);
      return;
    }
    const isActiveUtilityShell =
      payload.sessionId === activeUtilityShellSession?.id;
    if (isActiveUtilityShell && shellPanelActive) {
      const wasHydrated =
        shellTerminalHydratedSessionRef.current === payload.sessionId;
      recordShellOutput(payload.sessionId, payload.data);

      if (shellTerminalRef.current) {
        if (!wasHydrated) {
          hydrateShellTerminal(payload.sessionId);
          return;
        }
        shellTerminalRef.current.writeOutput(payload.sessionId, payload.data);
      }
      return;
    }
    if (shellPanelActive && shellRailLoading) {
      recordShellOutput(payload.sessionId, payload.data);
    }
  });

  useWailsEvent<[SessionLifecycleEvent]>("session:lifecycle", (payload) => {
    sessionActivity.handleSessionLifecycle(payload);
    if (payload.error) {
      setNotice(`${payload.status}: ${payload.error}`);
    }
  });

  useWailsEvent<[AppSnapshot]>("app:snapshot", (payload) => {
    dispatch({ type: "setSnapshot", snapshot: payload });
  });

  useWailsEvent<[PeerStateDTO]>("peer:state", (payload) => {
    setPeerState(payload);
  });

  useEffect(() => {
    let mounted = true;

    bootstrap()
      .then((result) => {
        if (!mounted) {
          return;
        }
        dispatch({ type: "setBootstrap", result });
        paneLayout.hydrateUIState(result.uiState);
        setPeerState(result.peerState);
        setUIHydrated(true);
      })
      .catch((error) => {
        if (!mounted) {
          return;
        }
        setNotice(String(error));
        setUIHydrated(true);
      });

    return () => {
      mounted = false;
    };
  }, []);

  useEffect(() => {
    if (
      !uiHydrated ||
      !snapshot ||
      activeSession ||
      !resolvedActiveSession
    ) {
      fallbackActivationRef.current = 0;
      return;
    }

    if (fallbackActivationRef.current === resolvedActiveSession.id) {
      return;
    }
    fallbackActivationRef.current = resolvedActiveSession.id;

    void activateSession(resolvedActiveSession.id)
      .then((nextSnapshot) => {
        dispatch({ type: "setSnapshot", snapshot: nextSnapshot });
      })
      .catch((error) => {
        handleError(error);
      });
  }, [activeSession, resolvedActiveSession, snapshot, uiHydrated]);

  useEffect(() => {
    setShellPanelSessionIds((current) => {
      let changed = false;
      const next = new Set<number>();
      for (const sessionId of current) {
        if (visibleSessionIds.has(sessionId)) {
          next.add(sessionId);
        } else {
          changed = true;
        }
      }
      return changed ? next : current;
    });
  }, [visibleSessionIds]);

  useEffect(() => {
    const previousSessionId = previousActiveSessionIdRef.current;
    previousActiveSessionIdRef.current = activeSessionId || null;
    if (
      !previousSessionId ||
      previousSessionId === activeSessionId ||
      !shellPanelSessionIds.has(previousSessionId)
    ) {
      return;
    }

    setShellPanelOpenForSession(previousSessionId, false);
    closeUtilityShellForSession(previousSessionId);
  }, [
    activeSessionId,
    closeUtilityShellForSession,
    setShellPanelOpenForSession,
    shellPanelSessionIds,
  ]);

  useEffect(() => {
    for (const sessionId of shellOutputHistoryRef.current.keys()) {
      if (!utilityShellSessionIds.has(sessionId)) {
        shellOutputHistoryRef.current.delete(sessionId);
      }
    }
    if (
      shellTerminalHydratedSessionRef.current &&
      !utilityShellSessionIds.has(shellTerminalHydratedSessionRef.current)
    ) {
      shellTerminalHydratedSessionRef.current = null;
    }
  }, [utilityShellSessionIds]);

  useEffect(() => {
    if (!activeSessionId) {
      if (paneLayout.diffPanelOpen && paneLayout.utilityPanelTab === "shell") {
        paneLayout.closeUtilityPanel();
      }
      return;
    }

    if (activeSessionShellPanelOpen) {
      if (!paneLayout.diffPanelOpen || paneLayout.utilityPanelTab !== "shell") {
        paneLayout.openUtilityPanel("shell");
      }
      return;
    }

    if (paneLayout.diffPanelOpen && paneLayout.utilityPanelTab === "shell") {
      paneLayout.closeUtilityPanel();
    }
  }, [
    activeSessionId,
    activeSessionShellPanelOpen,
    paneLayout.diffPanelOpen,
    paneLayout.utilityPanelTab,
  ]);

  useEffect(() => {
    if (shellPanelActive && activeUtilityShellSession) {
      setShellRailLoading(false);
      setShellRailError(null);
      return;
    }

    setShellRailLoading(false);
    setShellRailError(null);
  }, [activeUtilityShellSession, shellPanelActive]);

  useEffect(() => {
    if (!shellPanelActive) {
      shellTerminalHydratedSessionRef.current = null;
      return;
    }
    if (!activeUtilityShellSession) {
      return;
    }

    const frame = window.requestAnimationFrame(() => {
      hydrateShellTerminal(activeUtilityShellSession.id);
    });
    return () => {
      window.cancelAnimationFrame(frame);
    };
  }, [activeUtilityShellSession, shellPanelActive]);

  useEffect(() => {
    if (!shellPanelActive) {
      shellRequestRef.current += 1;
      setShellRailLoading(false);
      setShellRailError(null);
      return;
    }
    if (!activeWorktree) {
      shellRequestRef.current += 1;
      setShellRailLoading(false);
      setShellRailError(null);
      return;
    }
    if (activeUtilityShellSession) {
      setShellRailLoading(false);
      setShellRailError(null);
      return;
    }

    const requestId = shellRequestRef.current + 1;
    shellRequestRef.current = requestId;
    setShellRailLoading(true);
    setShellRailError(null);

    void ensureWorktreeShellSession(activeWorktree.id)
      .then((nextSnapshot) => {
        const ensuredShellSession = findUtilityShellSessionInSnapshot(
          nextSnapshot,
          activeWorktree.id,
        );
        const requestStillActive = shellRequestRef.current === requestId;

        if (!requestStillActive) {
          if (!ensuredShellSession) {
            return;
          }
          if (!openShellWorktreeIdsRef.current.has(activeWorktree.id)) {
            void killSession(ensuredShellSession.id).catch((error) => {
              handleError(error);
            });
            return;
          }
          dispatch({ type: "setSnapshot", snapshot: nextSnapshot });
          return;
        }

        dispatch({ type: "setSnapshot", snapshot: nextSnapshot });
        setShellRailLoading(false);
        setShellRailError(null);
      })
      .catch((error) => {
        if (shellRequestRef.current !== requestId) {
          return;
        }
        setShellRailLoading(false);
        setShellRailError(String(error));
      });
  }, [
    activeUtilityShellSession,
    activeWorktree,
    paneLayout.diffPanelOpen,
    paneLayout.utilityPanelTab,
    shellPanelActive,
  ]);

  const openWorkspaceFlow = async () => {
    try {
      const workspace = await chooseWorkspace();
      if (!workspace) {
        return;
      }
      if (availableAgents.length === 0) {
        setNotice("No installed agents found.");
        return;
      }
      dispatch({
        type: "openWorkspacePicker",
        picker: {
          defaultAgentId: defaultAgentId(snapshot),
          workspace,
        },
      });
    } catch (error) {
      handleError(error);
    }
  };

  const openSessionFlow = (repo: RepoDTO, defaultWorktreeId: number) => {
    if (availableAgents.length === 0) {
      setNotice("No installed agents found.");
      return;
    }

    const defaults = nextWorktreeDefaults(
      repo,
      activeWorktree && activeWorktree.repoId === repo.id ? activeWorktree : null,
    );

    dispatch({
      type: "openSessionLauncher",
      launcher: {
        defaultAgentId: defaultAgentId(snapshot),
        defaultBranchName: defaults.branchName,
        defaultSourceRef: defaults.sourceRef,
        defaultWorktreeId: defaultWorktreeId || repo.worktrees[0]?.id || 0,
        repo,
      },
    });
  };

  const openSessionForRepo = (repoId: number) => {
    const repo = repoById.get(repoId);
    if (!repo) {
      return;
    }

    openSessionFlow(
      repo,
      activeWorktree?.repoId === repo.id
        ? activeWorktree.id
        : (repo.worktrees[0]?.id ?? 0),
    );
  };

  const launchWorkspaceFromPicker = async (agentId: string) => {
    if (!state.workspacePicker) {
      return;
    }
    if (!(await fileEditorShell.confirmNavigation())) {
      return;
    }

    dispatch({ type: "setLaunching", launching: true });
    setNotice(null);

    try {
      const nextSnapshot = await createWorkspaceSession(
        state.workspacePicker.workspace.rootPath,
        agentId,
      );
      dispatch({ type: "setSnapshot", snapshot: nextSnapshot });
      dispatch({ type: "closeModals" });
    } catch (error) {
      handleError(error);
    } finally {
      dispatch({ type: "setLaunching", launching: false });
    }
  };

  const launchSessionFromDialog = async (selection: SessionLaunchSelection) => {
    if (!state.sessionLauncher) {
      return;
    }
    if (!(await fileEditorShell.confirmNavigation())) {
      return;
    }

    dispatch({ type: "setLaunching", launching: true });
    setNotice(null);

    try {
      const nextSnapshot =
        selection.mode === "existing"
          ? await createSession(selection.worktreeId, selection.agentId)
          : await createWorktreeSession(state.sessionLauncher.repo.id, {
              agentId: selection.agentId,
              branchName: selection.branchName,
              mode: "new-branch",
              path: suggestWorktreePath(
                state.sessionLauncher.repo.rootPath,
                selection.branchName,
              ),
              sourceRef: state.sessionLauncher.defaultSourceRef,
            });
      dispatch({ type: "setSnapshot", snapshot: nextSnapshot });
      dispatch({ type: "closeModals" });
    } catch (error) {
      handleError(error);
    } finally {
      dispatch({ type: "setLaunching", launching: false });
    }
  };

  const activateSessionFlow = async (
    sessionId: number,
    options?: { skipNavigationConfirm?: boolean },
  ) => {
    if (
      snapshot?.activeSessionId === sessionId ||
      (!options?.skipNavigationConfirm &&
        !(await fileEditorShell.confirmNavigation()))
    ) {
      return;
    }

    try {
      const nextSnapshot = await activateSession(sessionId);
      dispatch({ type: "setSnapshot", snapshot: nextSnapshot });
    } catch (error) {
      handleError(error);
    }
  };

  const killSessionFlow = async (sessionId: number) => {
    if (
      snapshot?.activeSessionId === sessionId &&
      !(await fileEditorShell.confirmNavigation())
    ) {
      return;
    }

    try {
      const nextSnapshot = await killSession(sessionId);
      dispatch({ type: "setSnapshot", snapshot: nextSnapshot });
    } catch (error) {
      handleError(error);
    }
  };

  const dismissTransientUI = async () => {
    if (state.commandPalette || state.workspacePicker || state.sessionLauncher) {
      dispatch({ type: "closeModals" });
      return true;
    }
    if (activeFile) {
      return await fileEditorShell.focusTerminal();
    }
    if (paneLayout.diffPanelFullscreen) {
      return await fileEditorShell.dismissUtilityOverlay();
    }
    if (paneLayout.diffPanelOpen) {
      return await closeActiveUtilityPanel();
    }

    return false;
  };

  const cycleSessions = async (direction: 1 | -1) => {
    const target = sessionCycleTarget(snapshot, visibleSessions, direction);
    if (target) {
      await activateSessionFlow(target.id);
    }
  };

  const focusFilesPanel = useCallback(async () => {
    if (!activeWorktree) {
      return false;
    }

    if (
      (!paneLayout.diffPanelOpen || paneLayout.utilityPanelTab !== "files") &&
      !(await toggleNonShellUtilityPanel("files"))
    ) {
      return false;
    }

    window.requestAnimationFrame(() => {
      filesPanelRef.current?.focusPrimaryAction();
    });
    return true;
  }, [
    activeWorktree,
    paneLayout.diffPanelOpen,
    paneLayout.utilityPanelTab,
    toggleNonShellUtilityPanel,
  ]);

  const ensureDiffPanelVisible = useCallback(async () => {
    if (
      paneLayout.diffPanelOpen &&
      paneLayout.utilityPanelTab === "diff"
    ) {
      return true;
    }

    return await toggleNonShellUtilityPanel("diff");
  }, [
    paneLayout.diffPanelOpen,
    paneLayout.utilityPanelTab,
    toggleNonShellUtilityPanel,
  ]);

  const performAppAction = async (action: MenuAction) => {
    switch (action) {
      case "new-workspace":
        await openWorkspaceFlow();
        return;
      case "new-session":
        if (activeRepo) {
          openSessionFlow(
            activeRepo,
            activeWorktree?.repoId === activeRepo.id
              ? activeWorktree.id
              : (activeRepo.worktrees[0]?.id ?? 0),
          );
          return;
        }
        await openWorkspaceFlow();
        return;
      case "close-session":
        if (activeSessionId) {
          await killSessionFlow(activeSessionId);
        }
        return;
      case "save-file-editor":
        fileEditorShell.saveFileEditor();
        return;
      case "toggle-sidebar":
        paneLayout.toggleSidebar();
        return;
      case "toggle-diff":
        await toggleNonShellUtilityPanel("diff");
        return;
      case "toggle-files":
        await toggleNonShellUtilityPanel("files");
        return;
      case "toggle-shell":
        await toggleShellPanelForActiveSession();
        return;
      case "toggle-peers":
        await toggleNonShellUtilityPanel("peers");
        return;
      case "toggle-diff-fullscreen":
        await fileEditorShell.toggleDiffFullscreen();
        return;
      case "focus-terminal":
        await fileEditorShell.focusTerminal();
        return;
      case "focus-files-panel":
        await focusFilesPanel();
        return;
      case "zoom-out-terminal":
        paneLayout.zoomOutTerminal();
        return;
      case "reset-terminal-zoom":
        paneLayout.resetTerminalZoom();
        return;
      case "zoom-in-terminal":
        paneLayout.zoomInTerminal();
        return;
      case "refresh-diff":
        if (await ensureDiffPanelVisible()) {
          void diffPanel.refreshDiffPanel();
        }
        return;
      case "zoom-out-diff":
        if (await ensureDiffPanelVisible()) {
          diffPanel.zoomOut();
        }
        return;
      case "reset-diff-zoom":
        if (await ensureDiffPanelVisible()) {
          diffPanel.resetDiffTextZoom();
        }
        return;
      case "zoom-in-diff":
        if (await ensureDiffPanelVisible()) {
          diffPanel.zoomIn();
        }
        return;
      case "previous-session":
      case "previous-session-alt":
        await cycleSessions(-1);
        return;
      case "next-session":
      case "next-session-alt":
        await cycleSessions(1);
        return;
      case "command-palette":
        dispatch({ type: "openCommandPalette" });
        return;
      case "dismiss-overlay":
        await dismissTransientUI();
        return;
    }
  };

  useGlobalCommands({ performAppAction });

  useEffect(() => {
    if (!uiHydrated) {
      return;
    }
    const splash = document.getElementById("startup-splash");
    if (splash) {
      splash.remove();
    }
  }, [uiHydrated]);

  if (isBootstrapping) {
    return (
      <div className="app-shell">
        <div className="drag-strip" />
        <div className="launch-splash">
          <div className="launch-splash__content">
            <img
              alt="Helm"
              className="launch-splash__logo"
              src={splashLogoPath}
            />
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="app-shell">
      <div className="drag-strip" />

      <div
        ref={paneLayout.windowContentRef}
        className={`window-content${paneLayout.diffPanelFullscreen ? " is-diff-fullscreen" : ""}`}
        style={paneLayout.windowContentStyle}
      >
        <Sidebar
          open={paneLayout.sidebarOpen}
          repos={sidebarRepos}
          onActivateSession={(sessionId) => {
            void activateSessionFlow(sessionId);
          }}
          onCloseSession={(sessionId) => {
            void killSessionFlow(sessionId);
          }}
          onOpenSession={openSessionForRepo}
          onOpenWorkspace={() => {
            void openWorkspaceFlow();
          }}
          onToggleRepo={(repoKey) => {
            dispatch({ type: "toggleRepo", repoKey });
          }}
          onToggleSidebar={paneLayout.toggleSidebar}
        />

        <div
          aria-hidden={!paneLayout.sidebarOpen}
          className={`sidebar-resizer${paneLayout.sidebarOpen ? "" : " is-hidden"}`}
          onPointerDown={paneLayout.beginSidebarResize}
        />

        <UtilityPanel
          clearingPeerMessages={peerPanel.clearingPeerMessages}
          deletingPeerMessageId={peerPanel.deletingPeerMessageId}
          diffBodyState={diffPanel.bodyState}
          diffPanelStyle={diffPanel.diffPanelStyle}
          diffTextZoom={diffPanel.diffTextZoom}
          filesBody={
            <FilesPanel
              ref={filesPanelRef}
              activeFilePath={filesPanel.activeFile?.path ?? null}
              activeWorktreeId={activeWorktree?.id ?? null}
              directoryStates={filesPanel.directoryStates}
              expandedDirectoryPaths={filesPanel.expandedDirectoryPaths}
              openingFilePath={filesPanel.openingFilePath}
              rootDirectoryState={filesPanel.rootDirectoryState}
              worktreeRootPath={activeWorktree?.rootPath ?? null}
              onLoadDirectory={filesPanel.loadDirectory}
              onOpenFile={filesPanel.openFile}
              onToggleDirectory={filesPanel.toggleDirectory}
            />
          }
          filesMeta={fileEditorShell.filesPanelMeta}
          filesTitle={fileEditorShell.filesPanelTitle}
          fullscreen={paneLayout.diffPanelFullscreen}
          isOpen={paneLayout.diffPanelOpen}
          livePeerCount={peerPanel.livePeerCount}
          livePeers={peerPanel.livePeers}
          recentMessageCount={peerPanel.recentMessageCount}
          recentMessages={peerPanel.recentMessages}
          repoName={activeRepo?.name ?? null}
          shellBody={
            activeWorktree ? (
              activeUtilityShellSession ? (
                <div className="utility-shell-panel">
                  <TerminalStage
                    ref={shellTerminalRef}
                    activeSessionId={activeUtilityShellSession.id}
                    autoFocusActive={shellPanelActive && terminalAutoFocusActive}
                    fontSize={paneLayout.terminalFontSize}
                    sessions={[activeUtilityShellSession]}
                    onInput={(sessionId, data) => {
                      void sendSessionInput(sessionId, data);
                    }}
                    onResize={(sessionId, cols, rows) => {
                      void resizeSession(sessionId, cols, rows);
                    }}
                    onSessionCwdChange={handleSessionCwdChange}
                  />
                </div>
              ) : shellRailLoading ? (
                <div className="diff-panel__empty">Starting shell…</div>
              ) : shellRailError ? (
                <div className="diff-panel__empty is-error">{shellRailError}</div>
              ) : (
                <div className="diff-panel__empty">Shell unavailable.</div>
              )
            ) : (
              <div className="diff-panel__empty">
                Select a session to open a shell.
              </div>
            )
          }
          tab={paneLayout.utilityPanelTab}
          utilityLabel={activeWorktree ? activeWorktreeMeta.label : null}
          zoomInEnabled={diffPanel.canZoomIn}
          zoomOutEnabled={diffPanel.canZoomOut}
          onClearPeerMessages={() => {
            void peerPanel.handleClearPeerMessages();
          }}
          onCommitDiffChanges={(message) => {
            return diffPanel.commitChanges(message);
          }}
          onClose={() => {
            void closeActiveUtilityPanel();
          }}
          onCreateDiffBranch={(branchName) => {
            return diffPanel.createBranch(branchName);
          }}
          onDeletePeerMessage={(messageId) => {
            void peerPanel.handleDeletePeerMessage(messageId);
          }}
          onChangeDiffMode={diffPanel.setMode}
          onOpenDiffFile={(path) => {
            void filesPanel.openFile(path);
          }}
          onPushDiffChanges={() => {
            void diffPanel.pushChanges();
          }}
          onRefreshDiff={() => {
            void diffPanel.refreshDiffPanel();
          }}
          onResetDiffTextZoom={diffPanel.resetDiffTextZoom}
          onSelectHistoryDiffBase={diffPanel.selectHistoryBase}
          onSelectHistoryDiffHead={diffPanel.selectHistoryHead}
          onStageDiffChanges={() => {
            void diffPanel.stageAll();
          }}
          onStageDiffPath={(path) => {
            void diffPanel.stagePath(path);
          }}
          onToggleDiffTarget={diffPanel.toggleDiffTarget}
          onUnstageDiffPath={(path) => {
            void diffPanel.unstagePath(path);
          }}
          onToggleFullscreen={() =>
            paneLayout.setDiffPanelFullscreen((current) => !current)
          }
          onZoomInDiff={diffPanel.zoomIn}
          onZoomOutDiff={diffPanel.zoomOut}
        />

        <div
          aria-hidden={!paneLayout.diffPanelOpen || paneLayout.diffPanelFullscreen}
          className={`diff-resizer${paneLayout.diffPanelOpen && !paneLayout.diffPanelFullscreen ? "" : " is-hidden"}`}
          onPointerDown={paneLayout.beginDiffPanelResize}
        />

        <main className="main-panel">
          <MainHeader
            activeAgentId={resolvedActiveSession?.adapterId ?? null}
            activeSessionLabel={fileEditorShell.activeSessionLabel}
            diffPanelActive={
              paneLayout.diffPanelOpen && paneLayout.utilityPanelTab === "diff"
            }
            fileEditorDirty={filesPanel.hasDirtyChanges}
            fileEditorOpen={Boolean(activeFile)}
            fileEditorSaving={activeFile?.saving ?? false}
            filesPanelActive={fileEditorShell.filesPanelActive}
            localOutstandingPeerCount={peerPanel.localOutstandingPeerCount}
            onCloseFileEditor={() => {
              void fileEditorShell.closeFileEditor();
            }}
            onSaveFileEditor={fileEditorShell.saveFileEditor}
            peersPanelActive={
              paneLayout.diffPanelOpen && paneLayout.utilityPanelTab === "peers"
            }
            shellPanelActive={shellPanelActive}
            sidebarOpen={paneLayout.sidebarOpen}
            subtitle={fileEditorShell.headerSubtitle}
            title={fileEditorShell.headerTitle}
            onToggleDiff={() => {
              void toggleNonShellUtilityPanel("diff");
            }}
            onToggleFiles={() => {
              void toggleNonShellUtilityPanel("files");
            }}
            onToggleShell={() => {
              void toggleShellPanelForActiveSession();
            }}
            onTogglePeers={() => {
              void toggleNonShellUtilityPanel("peers");
            }}
            onToggleSidebar={paneLayout.toggleSidebar}
          />

          <section className="terminal-panel">
            {resolvedActiveSession ? (
              <TerminalStage
                ref={terminalRef}
                activeSessionId={activeSessionId}
                autoFocusActive={terminalAutoFocusActive}
                fontSize={paneLayout.terminalFontSize}
                sessions={visibleSessions}
                onInput={(sessionId, data) => {
                  if (data.includes("\r") || data.includes("\n")) {
                    sessionActivity.armSessionActivity(sessionId);
                  }
                  void sendSessionInput(sessionId, data);
                }}
                onResize={(sessionId, cols, rows) => {
                  void resizeSession(sessionId, cols, rows);
                }}
                onSessionCwdChange={handleSessionCwdChange}
                onSessionModeChange={(sessionId, adapterId) => {
                  sessionActivity.handleSessionModeChange(
                    sessionId,
                    adapterId === "shell" ? "shell" : "agent",
                  );
                  void updateSessionMode(sessionId, adapterId).catch((error) => {
                    handleError(error);
                  });
                }}
              />
            ) : (
              <EmptySessionState
                onOpenWorkspace={() => {
                  void openWorkspaceFlow();
                }}
              />
            )}

            {activeFile ? (
              <div className="terminal-panel__overlay">
                <Suspense
                  fallback={
                    <div className="files-panel files-panel--editor">
                      <div className="files-panel__editor-shell files-panel__editor-shell--loading" />
                    </div>
                  }
                >
                  <LazyFileEditor
                    ref={fileEditorShell.fileEditorRef}
                    activeFile={activeFile}
                    onDirtyChange={filesPanel.setActiveFileDirty}
                    onSave={filesPanel.saveActiveFile}
                  />
                </Suspense>
              </div>
            ) : null}
          </section>

          {state.notice ? <div className="notice-banner">{state.notice}</div> : null}
        </main>
      </div>

      <AgentPicker
        agents={availableAgents}
        defaultAgentId={
          state.workspacePicker?.defaultAgentId ?? defaultAgentId(snapshot)
        }
        submitting={state.launching}
        target={state.workspacePicker?.workspace ?? null}
        onClose={() => dispatch({ type: "closeModals" })}
        onSelect={(agentId) => {
          void launchWorkspaceFromPicker(agentId);
        }}
      />

      <SessionLauncher
        agents={availableAgents}
        defaultAgentId={
          state.sessionLauncher?.defaultAgentId ?? defaultAgentId(snapshot)
        }
        defaultBranchName={
          state.sessionLauncher?.defaultBranchName ?? "feature/worktree"
        }
        defaultWorktreeId={state.sessionLauncher?.defaultWorktreeId ?? 0}
        repo={state.sessionLauncher?.repo ?? null}
        submitting={state.launching}
        onClose={() => dispatch({ type: "closeModals" })}
        onSelect={(selection) => {
          void launchSessionFromDialog(selection);
        }}
      />

      <CommandPalette
        open={state.commandPalette}
        repos={repos}
        sessionPaths={sessionPaths}
        activeSessionId={activeSessionId}
        activeWorktreeId={activeWorktree?.id ?? null}
        onActivateSession={(sessionId) => {
          dispatch({ type: "closeModals" });
          void (async () => {
            if (!(await fileEditorShell.closeFileEditor())) {
              return;
            }
            await activateSessionFlow(sessionId, {
              skipNavigationConfirm: true,
            });
          })();
        }}
        onOpenFile={(target) => {
          dispatch({ type: "closeModals" });
          void filesPanel.openFile(
            target.path,
            target.line !== undefined && target.column !== undefined
              ? { line: target.line, column: target.column }
              : undefined,
            target.requireFreshContent ? { forceReload: true } : undefined,
          );
        }}
        onAction={(action) => {
          dispatch({ type: "closeModals" });
          void performAppAction(action);
        }}
        onClose={() => dispatch({ type: "closeModals" })}
      />
    </div>
  );
}

export default App;
