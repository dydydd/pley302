import { createContext, useCallback, useContext, useEffect, useState, useSyncExternalStore } from 'react';

const CacheContext = createContext(null);
const MAX_ENTRIES = 64;
const MAX_AGE = 15 * 60_000;

function createCache() {
  const entries = new Map();
  const listeners = new Map();

  function publish(key, entry) {
    entries.delete(key);
    entries.set(key, entry);
    for (const [oldKey, oldEntry] of entries) {
      if (entries.size <= MAX_ENTRIES) break;
      if (!oldEntry.pending && !listeners.has(oldKey)) entries.delete(oldKey);
    }
    listeners.get(key)?.forEach((notify) => notify());
  }

  return {
    get(key) {
      return entries.get(key);
    },
    subscribe(key, notify) {
      if (!listeners.has(key)) listeners.set(key, new Set());
      const group = listeners.get(key);
      group.add(notify);
      return () => {
        group.delete(notify);
        if (!group.size) listeners.delete(key);
      };
    },
    read(key, load, maxAge, force) {
      const entry = entries.get(key);
      const now = Date.now();
      if (entry?.pending || (!force && entry && now - entry.checkedAt < maxAge)) return;
      const stale = entry && now - entry.savedAt < MAX_AGE ? entry : undefined;
      const controller = new AbortController();
      publish(key, { data: stale?.data, savedAt: stale?.savedAt, pending: controller });
      load(key, { signal: controller.signal }).then(
        (data) => {
          if (!controller.signal.aborted) {
            const now = Date.now();
            publish(key, { data, savedAt: now, checkedAt: now });
          }
        },
        (error) => {
          if (!controller.signal.aborted) publish(key, {
            data: error.status === 401 || error.status === 403 ? undefined : stale?.data,
            savedAt: stale?.savedAt,
            checkedAt: Date.now(),
            error: error.message,
          });
        },
      );
    },
    clear() {
      for (const entry of entries.values()) entry.pending?.abort();
      entries.clear();
    },
  };
}

export function PortalCache({ children }) {
  const [cache] = useState(createCache);
  useEffect(() => () => cache.clear(), [cache]);
  return <CacheContext.Provider value={cache}>{children}</CacheContext.Provider>;
}

export function useCachedPortalResource(load, key, maxAge) {
  const cache = useContext(CacheContext);
  const subscribe = useCallback((notify) => cache.subscribe(key, notify), [cache, key]);
  const snapshot = useCallback(() => cache.get(key), [cache, key]);
  const result = useSyncExternalStore(subscribe, snapshot);
  const refresh = useCallback(() => cache.read(key, load, maxAge, true), [cache, key, load, maxAge]);

  useEffect(() => {
    function update() {
      if (!document.hidden) cache.read(key, load, maxAge, false);
    }
    update();
    window.addEventListener('focus', update);
    document.addEventListener('visibilitychange', update);
    return () => {
      window.removeEventListener('focus', update);
      document.removeEventListener('visibilitychange', update);
    };
  }, [cache, key, load, maxAge]);

  const data = Date.now() - result?.savedAt < MAX_AGE ? result.data : undefined;
  return {
    data,
    error: result?.error,
    loading: result === undefined || Boolean(result.pending && data === undefined),
    refresh,
  };
}
