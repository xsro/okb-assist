<template>
  <section class="mentions" :aria-busy="loading">
    <h3>提及此文献的笔记 <span v-if="!loading && !failed">{{ notes.length }}</span></h3>
    <p v-if="loading">正在查找笔记…</p>
    <p v-else-if="failed">关联笔记加载失败。<button class="btn btn-sm btn-outline" @click="load">重试</button></p>
    <p v-else-if="!notes.length">在笔记正文中写入 <code>OKB#{{ docId }}</code>，保存后即可在这里看到。</p>
    <template v-else>
      <router-link v-for="note in notes.slice(0, shown)" :key="note.id"
        :to="{ name: 'notes', params: { id: note.id } }" class="mention">
        <strong>{{ note.title }}</strong><small v-if="note.visibility === 'private'">私有</small>
        <p>{{ note.excerpt }}</p>
      </router-link>
      <button v-if="notes.length > shown" class="btn btn-sm btn-outline" @click="shown += 5">显示更多（还有 {{ notes.length - shown }} 篇）</button>
    </template>
  </section>
</template>

<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { getDocumentMentions } from '@/api/notes'

const props = defineProps<{ docId: number }>()
const notes = ref<Awaited<ReturnType<typeof getDocumentMentions>>['notes']>([])
const shown = ref(5)
const loading = ref(true)
const failed = ref(false)
async function load() {
  loading.value = true
  failed.value = false
  try {
    notes.value = (await getDocumentMentions(props.docId)).notes
  } catch {
    failed.value = true
  } finally {
    loading.value = false
  }
}
onMounted(load)
</script>

<style scoped>
.mentions { padding: 14px 16px; border: 1px solid var(--border); border-radius: 8px; background: var(--bg-white); overflow-wrap: anywhere; }
h3 { margin: 0; font-size: 16px; }
span, small { margin-left: 6px; color: var(--text-muted); font-size: 13px; font-weight: normal; }
p { margin: 6px 0 0; color: var(--text-secondary); font-size: 14px; }
.mention { display: block; padding: 10px 0; color: var(--primary-dark); text-decoration: none; }
.mention + .mention { border-top: 1px solid var(--border); }
.mention:hover strong { text-decoration: underline; }
</style>
