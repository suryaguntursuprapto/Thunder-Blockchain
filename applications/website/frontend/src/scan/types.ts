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
  /** The validator a Stake delegates to; null (or absent, from older nodes) otherwise. */
  delegate_to?: string | null
  /** The validator an Unstake ended a delegation to. */
  undelegated_from?: string | null
  /** What a partial unstake takes, nano-THDR; null when it takes everything. */
  unstake_amount?: string | null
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
  /** Where the other half of the block income goes; null means it is burned. */
  treasury?: string | null
  /** Share of the base fee of a contract call paid to the contract's creator. */
  developerSharePercent?: number | null
  /** Share of delegators' rewards a validator keeps. */
  delegationCommissionPercent?: number | null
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
  /** The most of all stake delegations may lift one validator to; null
   *  where the network sets no such limit (absent from older APIs). */
  validatorShareCap?: { percent: number; min_validators: number; applies: boolean } | null
}

export interface Validator {
  address: string
  /** Its weight: its own stake plus what was delegated to it. */
  stake: string
  /** What others delegated to it; absent from older nodes. */
  delegated?: string
  in_committee: boolean
  is_active: boolean
}

export interface Validators {
  epoch: number
  validators: Validator[]
  slashed: string[]
  /** Unstaked coins waiting to be paid out; still slashable until then. */
  unbonding: {
    address: string
    amount: string
    release_epoch: number
    /** Of the amount, what was undelegated rather than a validator's own stake. */
    delegated?: string
    /** The validator it was delegated to. */
    delegated_to?: string | null
  }[]
}

/** What an address has at stake. Amounts are nano-THDR strings. */
export interface Staking {
  /** As a validator, its own coins. */
  ownStake: string
  /** As a validator, what others delegated to it. */
  delegatedToIt: string
  acceptsDelegations: boolean
  commissionPercent: number
  /** As a delegator, the validator and what its share is worth now. */
  delegation: { validator: string; amount: string } | null
}

export interface Account {
  address: string
  balance: string
  nonce: number
  isContract: boolean
  codeLength: number
  /** null from nodes without delegation. */
  staking?: Staking | null
  transactions: Tx[]
}
