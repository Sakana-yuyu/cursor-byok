// 标签只复用本仓库同一提交通过全部检查的主分支构建。诊断日志不进入发布目录。
import { execFileSync } from 'node:child_process'
import { appendFileSync } from 'node:fs'
import { pathToFileURL } from 'node:url'

const expected = ['linux-x64', 'macos-arm64', 'macos-x64', 'rust-windows-x64', 'windows-arm64', 'windows-x32', 'windows-x64']
const validId = id => Number.isSafeInteger(id) && id > 0

export function selectBuild(repository, sha, api) {
  const base = `repos/${repository}/actions`
  const query = new URLSearchParams({ branch: 'main', event: 'push', status: 'success', head_sha: sha, per_page: '1' })
  const [run] = api(`${base}/workflows/build.yml/runs?${query}`).workflow_runs
  if (!run) return null
  if (!validId(run.id) || run.head_sha !== sha || run.head_branch !== 'main' ||
      run.path !== '.github/workflows/build.yml' || run.event !== 'push' ||
      run.repository?.full_name !== repository || run.head_repository?.full_name !== repository ||
      run.status !== 'completed' || run.conclusion !== 'success') {
    throw new Error('构建来源与标签不一致，停止发布')
  }

  const { artifacts } = api(`${base}/runs/${run.id}/artifacts?per_page=100`)
  const ids = []
  for (const name of expected) {
    const matches = artifacts.filter(item => item.name === name)
    if (matches.length > 1) throw new Error(`归档名称重复：${name}`)
    const item = matches[0]
    if (!item || item.expired) return null
    const source = item.workflow_run
    if (!validId(item.id) || ids.includes(item.id) || !validId(item.size_in_bytes) ||
        item.expired !== false || !/^sha256:[a-f0-9]{64}$/.test(item.digest) ||
        source?.id !== run.id || source.head_sha !== sha || source.head_branch !== 'main') {
      throw new Error(`归档标识、来源或摘要无效：${name}`)
    }
    ids.push(item.id)
  }
  return { runId: run.id, ids: ids.join(',') }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { GITHUB_REPOSITORY, GITHUB_SHA, GITHUB_OUTPUT } = process.env
  const selected = selectBuild(GITHUB_REPOSITORY, GITHUB_SHA, endpoint =>
    JSON.parse(execFileSync('gh', ['api', endpoint], { encoding: 'utf8' })))
  if (selected) {
    console.log(`复用同一提交的构建 ${selected.runId}，只下载已核对的七个归档`)
    appendFileSync(GITHUB_OUTPUT, `run=${selected.runId}\nids=${selected.ids}\n`)
  } else {
    console.log('没有完整且有效的同提交主分支产物，将执行全部检查和构建')
  }
}
