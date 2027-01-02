<template>
  <div class="creator-list">
    <div v-for="(person, index) in model" :key="index" class="creator">
      <div class="creator-head">
        <strong>{{ label }} {{ index + 1 }}</strong>
        <button class="btn btn-sm btn-outline" :disabled="index === 0" @click="moveUp(index)">上移</button>
        <button class="btn btn-sm btn-outline-danger" @click="model.splice(index, 1)">移除</button>
      </div>
      <div class="creator-fields">
        <label>全名或机构名<input v-model="person.name" placeholder="可只填全名，或只填姓、名" /></label>
        <label>姓<input v-model="person.family" /></label>
        <label>名<input v-model="person.given" /></label>
        <label>ORCID<input v-model="person.orcid" /></label>
        <label v-if="person.affiliations == null || (Array.isArray(person.affiliations) && person.affiliations.every(a => typeof a === 'string'))" class="affiliations">
          所属机构
          <input :value="person.affiliations?.join('; ')" placeholder="多个机构用分号分隔"
            @change="person.affiliations = parseList(($event.target as HTMLInputElement).value)" />
        </label>
        <span v-else>机构含结构化信息，可在高级 JSON 中编辑。</span>
      </div>
    </div>
    <button class="btn btn-sm btn-outline" @click="model = [...(model || []), {}]">＋ 添加{{ label }}</button>
  </div>
</template>

<script setup lang="ts">
import type { Creator } from '@/types/document'
import { parseList } from '@/utils/metadata'

defineProps<{ label: string }>()
const model = defineModel<Creator[]>({ default: () => [] })

function moveUp(index: number) {
  const [person] = model.value.splice(index, 1)
  model.value.splice(index - 1, 0, person)
}
</script>

<style scoped>
.creator {
  margin-bottom: 8px;
  padding: 10px;
  border-radius: 8px;
  border: 1px solid var(--border-color, #ddd);
}
.creator-head { display: flex; gap: 8px; align-items: center; margin-bottom: 8px; }
.creator-head strong { margin-right: auto; }
.creator-fields { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 8px; }
.creator-fields label { margin: 0; }
.creator-fields input { display: block; margin-top: 4px; width: 100%; }
.affiliations { grid-column: span 2; }
@media (max-width: 768px) {
  .creator-fields { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .creator-fields label:first-child, .affiliations { grid-column: 1 / -1; }
  .creator-head button, .creator-fields input, .creator-list > button { min-height: 44px; }
}
</style>
