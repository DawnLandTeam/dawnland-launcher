import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { defineComponent } from 'vue';
import { mount } from '@vue/test-utils';
import { useTaskStatusReload } from './useTaskStatusReload';

describe('useTaskStatusReload', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  function mountHarness(reloadFn: () => void | Promise<void>) {
    const Comp = defineComponent({
      setup() {
        useTaskStatusReload(reloadFn);
        return {};
      },
      template: '<div />',
    });
    return mount(Comp);
  }

  it('debounces reload calls for terminal task statuses and instances-changed events', async () => {
    const reloadFn = vi.fn();
    const wrapper = mountHarness(reloadFn);

    globalThis.dispatchEvent(new CustomEvent('task-status-changed', { detail: { status: 'Running' } }));
    vi.advanceTimersByTime(300);
    expect(reloadFn).not.toHaveBeenCalled();

    globalThis.dispatchEvent(new CustomEvent('task-status-changed', { detail: { status: 'Completed' } }));
    vi.advanceTimersByTime(100);
    globalThis.dispatchEvent(new CustomEvent('instances-changed'));
    vi.advanceTimersByTime(249);
    expect(reloadFn).not.toHaveBeenCalled();

    vi.advanceTimersByTime(1);
    await Promise.resolve();
    expect(reloadFn).toHaveBeenCalledTimes(1);

    wrapper.unmount();
  });

  it('clears pending timer on unmount and catches rejected async reload functions', async () => {
    const failingReload = vi.fn().mockRejectedValue(new Error('reload failed'));
    const wrapper = mountHarness(failingReload);

    globalThis.dispatchEvent(new CustomEvent('task-status-changed', { detail: { status: 'Failed' } }));
    vi.advanceTimersByTime(250);
    await Promise.resolve();
    await Promise.resolve();
    expect(failingReload).toHaveBeenCalledTimes(1);

    globalThis.dispatchEvent(new CustomEvent('instances-changed'));
    wrapper.unmount();
    vi.advanceTimersByTime(300);
    expect(failingReload).toHaveBeenCalledTimes(1);
  });
});
