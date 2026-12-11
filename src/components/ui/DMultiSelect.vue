<script setup lang="ts">
import { ref, computed, watch, nextTick, onUnmounted } from 'vue';
import type { Component } from 'vue';
import { onClickOutside } from '@vueuse/core';
import { ChevronDown, Check, Search } from '@lucide/vue';

export interface SelectOption {
  label: string;
  value: string | number;
  disabled?: boolean;
  group?: string;
  icon?: Component;
}

interface DropdownStyles {
  top?: string;
  bottom?: string;
  left: string;
  width?: string;
  maxHeight: string;
}

const DROPDOWN_MAX_HEIGHT = 320;
const DROPDOWN_OFFSET = 4;
const VIEWPORT_PADDING = 8;

const props = defineProps<{
  options: SelectOption[];
  modelValue: (string | number)[];
  placeholder?: string;
  disabled?: boolean;
}>();

const emit = defineEmits<{
  (e: 'update:modelValue', value: (string | number)[]): void;
}>();

const isOpen = ref(false);
const openUpward = ref(false);
const targetRef = ref<HTMLElement | null>(null);
const triggerRef = ref<HTMLButtonElement | null>(null);
const dropdownRef = ref<HTMLElement | null>(null);
const searchInputRef = ref<HTMLInputElement | null>(null);
const searchQuery = ref('');
const dropdownStyles = ref<DropdownStyles>({
  top: '0px',
  left: '0px',
  maxHeight: `${DROPDOWN_MAX_HEIGHT}px`,
});

onClickOutside(
  targetRef,
  () => {
    isOpen.value = false;
  },
  {
    ignore: [dropdownRef],
  },
);

const updatePosition = () => {
  const anchor = triggerRef.value ?? targetRef.value;
  if (!anchor) return;

  const rect = anchor.getBoundingClientRect();
  const winWidth = globalThis.window === undefined ? 1024 : globalThis.window.innerWidth || 1024;
  const winHeight = globalThis.window === undefined ? 768 : globalThis.window.innerHeight || 768;

  const spaceBelow = Math.max(0, winHeight - rect.bottom - DROPDOWN_OFFSET - VIEWPORT_PADDING);
  const spaceAbove = Math.max(0, rect.top - DROPDOWN_OFFSET - VIEWPORT_PADDING);

  const shouldOpenUpward = spaceBelow < DROPDOWN_MAX_HEIGHT && spaceAbove > spaceBelow;
  openUpward.value = shouldOpenUpward;

  const availableVertical = shouldOpenUpward ? spaceAbove : spaceBelow;
  const maxHeight = Math.min(DROPDOWN_MAX_HEIGHT, Math.max(80, availableVertical));

  const maxViewportWidth = Math.max(0, winWidth - VIEWPORT_PADDING * 2);
  const measuredWidth = rect.width > 0 ? Math.min(rect.width, maxViewportWidth) : 0;
  const clampedLeft =
    measuredWidth > 0
      ? Math.max(VIEWPORT_PADDING, Math.min(rect.left, winWidth - measuredWidth - VIEWPORT_PADDING))
      : Math.max(VIEWPORT_PADDING, rect.left);

  dropdownStyles.value = {
    top: shouldOpenUpward ? undefined : `${Math.round(rect.bottom + DROPDOWN_OFFSET)}px`,
    bottom: shouldOpenUpward ? `${Math.round(winHeight - rect.top + DROPDOWN_OFFSET)}px` : undefined,
    left: `${Math.round(clampedLeft)}px`,
    width: measuredWidth > 0 ? `${Math.round(measuredWidth)}px` : undefined,
    maxHeight: `${Math.round(maxHeight)}px`,
  };
};

const handleWindowScroll = (event: Event) => {
  if (!isOpen.value) return;
  if (dropdownRef.value && event.target instanceof Node && dropdownRef.value.contains(event.target)) {
    return;
  }
  updatePosition();
};

const attachListeners = () => {
  if (globalThis.window === undefined) return;
  globalThis.window.addEventListener('resize', updatePosition, { passive: true });
  globalThis.window.addEventListener('scroll', handleWindowScroll, { capture: true, passive: true });
};

const detachListeners = () => {
  if (globalThis.window === undefined) return;
  globalThis.window.removeEventListener('resize', updatePosition);
  globalThis.window.removeEventListener('scroll', handleWindowScroll, true);
};

watch(
  () => props.disabled,
  (disabled) => {
    if (disabled) {
      isOpen.value = false;
    }
  },
);

watch(isOpen, async (open) => {
  if (open) {
    searchQuery.value = '';
    updatePosition();
    attachListeners();
    await nextTick();
    updatePosition();
    searchInputRef.value?.focus({ preventScroll: true });
  } else {
    detachListeners();
    searchQuery.value = '';
  }
});

onUnmounted(() => {
  detachListeners();
});

const toggleOpen = () => {
  if (props.disabled) return;
  if (!isOpen.value) {
    updatePosition();
  }
  isOpen.value = !isOpen.value;
};

const toggleOption = (option: SelectOption) => {
  if (option.disabled) return;
  const newSet = new Set(props.modelValue);
  if (newSet.has(option.value)) {
    newSet.delete(option.value);
  } else {
    newSet.add(option.value);
  }
  emit('update:modelValue', Array.from(newSet));
};

const filteredOptions = computed(() => {
  if (!searchQuery.value) return props.options;
  const lowerQuery = searchQuery.value.toLowerCase();
  return props.options.filter(o => o.label.toLowerCase().includes(lowerQuery));
});

const groupedOptions = computed(() => {
  const groups: { name: string; options: SelectOption[] }[] = [];
  const ungrouped: SelectOption[] = [];
  const groupMap = new Map<string, SelectOption[]>();
  
  filteredOptions.value.forEach(opt => {
    if (opt.group) {
      if (!groupMap.has(opt.group)) {
        groupMap.set(opt.group, []);
      }
      groupMap.get(opt.group)!.push(opt);
    } else {
      ungrouped.push(opt);
    }
  });

  if (ungrouped.length > 0) {
    groups.push({ name: '', options: ungrouped });
  }

  groupMap.forEach((opts, name) => {
    groups.push({ name, options: opts });
  });

  return groups;
});

const selectedLabels = computed(() => {
  if (props.modelValue.length === 0) return props.placeholder || 'Please select...';
  return props.modelValue
    .map(val => props.options.find(o => o.value === val)?.label)
    .filter(Boolean)
    .join(', ');
});
</script>

<template>
  <div class="relative" ref="targetRef">
    <button
      ref="triggerRef"
      type="button"
      @click="toggleOpen"
      :disabled="disabled"
      :aria-expanded="isOpen"
      class="flex h-10 w-full items-center justify-between rounded-md border border-neutral-300 dark:border-zinc-700 bg-white dark:bg-zinc-900 px-3 py-2 text-sm text-neutral-900 dark:text-zinc-100 placeholder:text-neutral-500 dark:placeholder:text-zinc-400 focus:outline-none focus:ring-2 focus:ring-emerald-500 disabled:cursor-not-allowed disabled:opacity-50 transition-colors"
    >
      <span class="truncate flex-1 min-w-0 text-left block w-full pr-2" :title="selectedLabels">{{ selectedLabels }}</span>
      <ChevronDown class="h-4 w-4 opacity-50 shrink-0" />
    </button>

    <Teleport to="body">
      <transition
        enter-active-class="transition duration-100 ease-out"
        enter-from-class="transform scale-95 opacity-0"
        enter-to-class="transform scale-100 opacity-100"
        leave-active-class="transition duration-75 ease-in"
        leave-from-class="transform scale-100 opacity-100"
        leave-to-class="transform scale-95 opacity-0"
      >
        <div
          v-if="isOpen"
          ref="dropdownRef"
          data-dmultiselect-dropdown
          :style="dropdownStyles"
          :class="[
            'fixed z-[300] min-w-[12rem] overflow-hidden flex flex-col rounded-md border border-neutral-200 dark:border-zinc-800 bg-white dark:bg-zinc-950 p-1 text-base shadow-lg ring-1 ring-black ring-opacity-5 focus:outline-none sm:text-sm',
            openUpward ? 'origin-bottom' : 'origin-top',
          ]"
        >
          <!-- Search Input -->
          <div class="p-1 pb-2 border-b border-neutral-100 dark:border-zinc-800 shrink-0" @click.stop @keydown.stop>
            <div class="relative flex items-center">
              <Search class="absolute left-2.5 h-4 w-4 text-neutral-500 dark:text-zinc-400" />
              <input
                ref="searchInputRef"
                type="text"
                v-model="searchQuery"
                :aria-label="$t('common.searchPlaceholder')"
                :placeholder="$t('common.searchPlaceholder')"
                class="flex h-8 w-full rounded-md border border-neutral-300 dark:border-zinc-700 bg-transparent px-3 py-1 pl-9 text-sm shadow-sm transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-emerald-500"
              />
            </div>
          </div>

          <div class="overflow-y-auto overflow-x-hidden custom-scrollbar flex-1 pt-1">
            <div v-for="(group, idx) in groupedOptions" :key="idx">
              <div v-if="group.name" class="px-2 py-1.5 text-xs font-semibold text-neutral-500 dark:text-zinc-400">
                {{ group.name }}
              </div>
              
              <div
                v-for="option in group.options"
                :key="option.value"
                @click="toggleOption(option)"
                @keydown.enter.prevent="toggleOption(option)"
                role="option"
                :aria-selected="modelValue.includes(option.value)"
                :aria-disabled="option.disabled ? 'true' : undefined"
                class="relative flex w-full cursor-default select-none items-center rounded-sm py-1.5 pl-8 pr-2 text-sm outline-none transition-colors"
                :class="[
                  option.disabled 
                    ? 'opacity-50 cursor-not-allowed text-neutral-500 dark:text-zinc-500' 
                    : 'cursor-pointer hover:bg-neutral-100 hover:text-neutral-900 dark:hover:bg-zinc-800 dark:hover:text-zinc-50 text-neutral-900 dark:text-zinc-100',
                ]"
              >
                <span class="absolute left-2 flex h-3.5 w-3.5 items-center justify-center">
                  <Check v-if="modelValue.includes(option.value)" class="h-4 w-4 text-emerald-600 dark:text-emerald-500" />
                </span>
                <component v-if="option.icon" :is="option.icon" class="h-4 w-4 shrink-0 opacity-70 mr-2" />
                <span class="truncate" :title="option.label">{{ option.label }}</span>
              </div>
            </div>
            <div v-if="filteredOptions.length === 0" class="py-6 text-center text-sm text-neutral-500">
              {{ $t('common.noMatchingOptions', 'No matching options') }}
            </div>
          </div>
        </div>
      </transition>
    </Teleport>
  </div>
</template>
