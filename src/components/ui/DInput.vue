<script setup lang="ts">
import { computed, useAttrs } from 'vue';

defineProps<{
  modelValue?: string | number;
}>();

const emit = defineEmits<{
  (e: 'update:modelValue', value: string): void;
}>();

const attrs = useAttrs();

const resolvedAriaLabel = computed<string | undefined>(() => {
  const ariaLabel = attrs['aria-label'];
  if (typeof ariaLabel === 'string' && ariaLabel.trim().length > 0) {
    return ariaLabel;
  }
  if (typeof attrs['aria-labelledby'] === 'string' && attrs['aria-labelledby'].trim().length > 0) {
    return undefined;
  }
  const placeholder = attrs.placeholder;
  if (typeof placeholder === 'string' && placeholder.trim().length > 0) {
    return placeholder;
  }
  return 'Input';
});

const handleInput = (event: Event) => {
  const target = event.target as HTMLInputElement;
  emit('update:modelValue', target.value);
};
</script>

<template>
  <input
    :value="modelValue"
    @input="handleInput"
    v-bind="attrs"
    :aria-label="resolvedAriaLabel"
    class="flex h-10 w-full rounded-md px-3 py-2 text-sm bg-white dark:bg-zinc-900 border border-neutral-300 dark:border-zinc-700 text-neutral-900 dark:text-zinc-100 placeholder:text-neutral-500 dark:placeholder:text-zinc-400 focus:outline-none focus:ring-2 focus:ring-emerald-500 disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
  />
</template>
