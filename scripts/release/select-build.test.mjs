import { test } from 'node:test'
import assert from 'node:assert/strict'
import { selectBuild } from './select-build.mjs'

const repository = 'owner/repo'
const sha = 'a'.repeat(40)
const run = {
  id: 101, head_branch: 'main', event: 'push', status: 'completed', conclusion: 'success',
  head_sha: sha, path: '.github/workflows/build.yml',
  repository: { full_name: repository }, head_repository: { full_name: repository },
}
const names = ['linux-x64', 'macos-arm64', 'macos-x64', 'rust-windows-x64', 'windows-arm64', 'windows-x32', 'windows-x64']
const artifacts = names.map((name, i) => ({
  id: 201 + i, name, size_in_bytes: 1024, expired: false, digest: 'sha256:' + '1'.repeat(64),
  workflow_run: { id: run.id, head_sha: sha, head_branch: 'main' },
}))

function select(candidate = run, files = artifacts) {
  return selectBuild(repository, sha, endpoint => {
    if (endpoint.includes('/workflows/build.yml/runs?')) {
      const query = new URLSearchParams(endpoint.split('?')[1])
      assert.equal(query.get('branch'), 'main')
      assert.equal(query.get('event'), 'push')
      assert.equal(query.get('head_sha'), sha)
      assert.equal(query.get('status'), 'success')
      return { workflow_runs: candidate ? [candidate] : [] }
    }
    assert.equal(endpoint, 'repos/owner/repo/actions/runs/101/artifacts?per_page=100')
    return { artifacts: files }
  })
}

test('同一提交只复用七个构建归档，忽略 Mac 诊断日志', () => {
  const files = [...artifacts, { name: 'macos-x64-diagnostics', id: 990 }]
  assert.deepEqual(select(run, files.reverse()), { runId: 101, ids: '201,202,203,204,205,206,207' })
})

test('没有通过的主分支构建时走完整验证', () => {
  assert.equal(select(null), null)
})

test('拒绝其他分支、仓库、事件、提交、工作流和未通过的记录', () => {
  for (const change of [
    { head_branch: 'dev' }, { event: 'pull_request' }, { head_sha: 'b'.repeat(40) },
    { conclusion: 'failure' }, { status: 'queued' }, { path: '.github/workflows/test.yml' },
    { repository: { full_name: 'fork/repo' } }, { head_repository: { full_name: 'fork/repo' } },
    { id: 0 },
  ]) assert.throws(() => select({ ...run, ...change }), /来源/)
})

test('缺包或过期走完整构建，不拼接其他任务的附件', () => {
  assert.equal(select(run, artifacts.slice(1)), null)
  assert.equal(select(run, [{ ...artifacts[0], expired: true }, ...artifacts.slice(1)]), null)
})

test('拒绝重复、空包、缺少摘要、混入其他提交或任务的附件', () => {
  assert.throws(() => select(run, [...artifacts, artifacts[0]]), /重复/)
  for (const change of [
    { id: artifacts[1].id }, { size_in_bytes: 0 }, { digest: null }, { digest: 'sha256:1' },
    { workflow_run: { ...artifacts[0].workflow_run, head_sha: 'c'.repeat(40) } },
    { workflow_run: { ...artifacts[0].workflow_run, id: 102 } },
    { workflow_run: { ...artifacts[0].workflow_run, head_branch: 'other' } },
  ]) assert.throws(() => select(run, [{ ...artifacts[0], ...change }, ...artifacts.slice(1)]), /归档/)
})

test('查询失败不当作构建成功', () => {
  assert.throws(() => selectBuild(repository, sha, () => { throw new Error('查询失败') }), /查询失败/)
})
