// What the ThunderScan API returns. Amounts in nano-THDR are decimal strings,
// so they stay exact past 2^53.

export type TxStatus = 'success' | 'failed' | 'pending' | 'unknown'
export type TxKind = 'Transfer' | 'ContractCall' | 'ContractDeploy' | 'Stake' | 'Unstake' | 'SystemReward' | 'StakeRelease'

export interface Tx {
  hash: string
  from: string
  to: string
  value: string
  nonce: number
  gas_limit: number
  gas_price: number
  kind: TxKind | string
  contract_address: string | null
  /** null while it waits in the mempool. */
  block_height: number | null
  timestamp: number | null
  status: TxStatus
  /** Known where the node recorded how the transaction ran. */
  gas_used: number | null
  fee: string | null
  error: string | null
}

export interface Block {
  height: number
  hash: string
  prev_hash: string
  state_root: string
  timestamp: number
  validator: string
  epoch: number
  round: number
  signatures: number
  evidence: number
  reward: string
  txn_count: number
  size: number
  /** null for blocks stored before nodes kept outcomes. */
  gas_used: number | null
  gas_limit: number
  base_fee: number
  transactions: Tx[]
}

export interface BlockPage {
  /** Height of the newest block. */
  height: number
  blocks: Block[]
  transactions: Tx[]
}

/** The network's rules, from its genesis. Amounts are nano-THDR strings. */
export interface ChainParams {
  minStake: string
  epochRounds: number
  blockSubsidy: string
  slashPercent: number
  /** Epochs unstaked coins stay slashable before they are paid out. */
  unbondingEpochs: number
}

export interface Stats {
  chainId: number
  /** Hash of block 0, which identifies the network. */
  networkId: string
  params: ChainParams
  blockHeight: number
  epoch: number
  round: number
  peers: number
  mempool: number
  committeeSize: number
  activeValidators: number
  slashedValidators: number
  totalStaked: string
}

export interface Validator {
  address: string
  stake: string
  in_committee: boolean
  is_active: boolean
}

export interface Validators {
  epoch: number
  validators: Validator[]
  slashed: string[]
  /** Unstaked coins waiting to be paid out; still slashable until then. */
  unbonding: { address: string; amount: string; release_epoch: number }[]
}

export interface Account {
  address: string
  balance: string
  nonce: number
  isContract: boolean
  codeLength: number
  transactions: Tx[]
}
