import { test } from 'node:test'
import assert from 'node:assert/strict'

import { afterClick, warnsAbout } from '../../src/services/patterns.ts'

test('a dismissed file is quiet, and all of them when the type is', () => {
  const none = { types: [], files: [] }
  const one = afterClick(none, { type: 'file-risk', target_key: '/shop/cart.py' })
  assert.deepEqual(one, { types: [], files: ['/shop/cart.py'] })
  assert.equal(warnsAbout(one, '/shop/cart.py'), false)
  assert.equal(warnsAbout(one, '/shop/stock.py'), true)
  assert.deepEqual(afterClick(one, { type: 'file-risk', target_key: '/shop/cart.py' }), one)

  const all = afterClick(one, { type: 'file-risk' })
  assert.deepEqual(all, { types: ['file-risk'], files: ['/shop/cart.py'] })
  assert.equal(warnsAbout(all, '/shop/stock.py'), false)
  assert.equal(warnsAbout(afterClick(one, { type: 'failed-command' }), '/shop/stock.py'), true)

  assert.deepEqual(afterClick(all, null), none)
})
