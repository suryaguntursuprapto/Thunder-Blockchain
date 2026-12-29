import { useState, type FormEvent } from 'react'
import { useNavigate } from 'react-router-dom'
import { Loader2, Search as SearchIcon } from 'lucide-react'
import { ApiError, api, isHex32 } from '../lib/api'
import { errorText, paths } from './format'

/**
 * One box for everything: a block height, a transaction hash or an address.
 * Hashes and addresses look the same (0x + 64 hex), so a hash that is not a
 * known transaction is opened as an address.
 */
export default function Search({ big = false }: { big?: boolean }) {
  const [text, setText] = useState('')
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const navigate = useNavigate()

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    const q = text.trim().replace(/^#/, '').replace(/,/g, '').toLowerCase()
    if (!q) return
    setError('')
    if (/^\d+$/.test(q)) {
      navigate(paths.block(Number(q)))
      setText('')
      return
    }
    const hex = q.startsWith('0x') ? q : `0x${q}`
    if (!isHex32(hex)) {
      setError('Enter a block number, or a transaction hash or address (0x followed by 64 hex characters).')
      return
    }
    setBusy(true)
    try {
      await api(`/api/tx/${hex}`)
      navigate(paths.tx(hex))
      setText('')
    } catch (err) {
      if (err instanceof ApiError && err.status === 404) {
        navigate(paths.address(hex))
        setText('')
      } else setError(errorText(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <form className={`ts-search ${big ? 'big' : ''}`} onSubmit={submit} role="search">
      <SearchIcon size={big ? 19 : 16} className="ts-search-icon" />
      <input
        value={text}
        onChange={e => { setText(e.target.value); setError('') }}
        placeholder={big ? 'Search by block number, transaction hash or address' : 'Block, tx hash or address'}
        aria-label="Search the testnet"
        spellCheck={false}
        autoComplete="off"
      />
      {big && <button type="submit" className="ts-search-go" disabled={busy}>{busy ? <Loader2 size={16} className="ts-spin" /> : 'Search'}</button>}
      {error && <div className="ts-search-error" role="alert">{error}</div>}
    </form>
  )
}
