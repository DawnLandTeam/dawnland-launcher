import { onMounted, onUnmounted } from 'vue';
import { createLogger } from '../utils/logger';

export type TaskStatus = 'Completed' | 'Failed' | 'Cancelled' | (string & {});

const logger = createLogger('useTaskStatusReload');

export function useTaskStatusReload(reloadFn: () => void | Promise<void>) {
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;

  const triggerDebouncedReload = () => {
    if (debounceTimer) {
      clearTimeout(debounceTimer);
    }
    debounceTimer = setTimeout(() => {
      debounceTimer = null;
      void Promise.resolve()
        .then(() => reloadFn())
        .catch((err: unknown) => {
          logger.warn('Debounced reload failed:', err);
        });
    }, 250);
  };

  const handleTaskStatusChanged = (e: Event) => {
    const customEvent = e as CustomEvent<{ status?: TaskStatus }>;
    const status = customEvent.detail?.status;
    if (status === 'Completed' || status === 'Failed' || status === 'Cancelled') {
      triggerDebouncedReload();
    }
  };

  const handleInstancesChanged = () => {
    triggerDebouncedReload();
  };

  onMounted(() => {
    globalThis.addEventListener('task-status-changed', handleTaskStatusChanged);
    globalThis.addEventListener('instances-changed', handleInstancesChanged);
  });

  onUnmounted(() => {
    if (debounceTimer) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
    globalThis.removeEventListener('task-status-changed', handleTaskStatusChanged);
    globalThis.removeEventListener('instances-changed', handleInstancesChanged);
  });
}
