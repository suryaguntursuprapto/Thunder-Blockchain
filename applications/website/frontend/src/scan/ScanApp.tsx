import { Navigate, Route, Routes } from 'react-router-dom'
import Layout from './Layout'
import { AddressPage, BlockPage, TxPage } from './pages/Details'
import Home from './pages/Home'
import { Blocks, Transactions } from './pages/Lists'
import { Developers, Mainnet, Validators } from './pages/Network'

/** ThunderScan, under /thunderscan. Every view has its own address, so the
 *  back button, reloading and sharing a link all work. */
export default function ScanApp() {
  return (
    <Routes>
      <Route element={<Layout />}>
        <Route path="testnet">
          <Route index element={<Home />} />
          <Route path="blocks" element={<Blocks />} />
          <Route path="txs" element={<Transactions />} />
          <Route path="block/:height" element={<BlockPage />} />
          <Route path="tx/:hash" element={<TxPage />} />
          <Route path="address/:address" element={<AddressPage />} />
          <Route path="validators" element={<Validators />} />
          <Route path="developers" element={<Developers />} />
          <Route path="*" element={<Navigate to="/thunderscan/testnet" replace />} />
        </Route>
        <Route path="mainnet" element={<Mainnet />} />
      </Route>
      <Route path="*" element={<Navigate to="/thunderscan/testnet" replace />} />
    </Routes>
  )
}
