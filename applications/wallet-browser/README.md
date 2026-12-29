# Thunder Wallet (browser extension)

Self-custody wallet for the Thunder Network. Keys are created, encrypted and
used for signing on this device; no key or seed phrase is sent to any server.

## Build

The wallet compiles its signing code from `Core-Engine/thunder-sdk`, so install
both:

```sh
(cd ../../Core-Engine/thunder-sdk && npm install)
npm install
npm run build
```

Then open `chrome://extensions`, turn on Developer mode, choose "Load unpacked"
and select `dist/`. Chrome 111 or newer is required.

## Tests

```sh
npm test
# Also run against a live node on 127.0.0.1:8080, with a funded key:
THUNDER_E2E_SECRET=<hex key> npm test
```

## Security model

- The vault is encrypted with AES-256-GCM. Its key is derived from the password
  with scrypt (N=2^17, r=8, p=1). There is no password recovery, only the seed phrase.
- While unlocked, the vault key is kept in `chrome.storage.session` (memory
  only). It is wiped by the lock button or after 15 idle minutes.
- Keys that older versions stored unencrypted are moved into the vault, checked,
  and then erased the first time a password is set.
- The chain id is fixed in `src/lib/chain.ts`, not taken from the node.
- Settings shows the recovery phrase or private key only after the password is
  entered again, and hides it after a minute. Changing the password re-encrypts
  the vault with a new salt.
- Settings lists every connected site; disconnecting one makes it ask again.
- The testnet node and ThunderScan address can be changed in Settings. Anything not
  on this computer must use https, and the wallet asks Chrome for access to that
  host only (`optional_host_permissions`), giving it up when you switch away.

## For websites

`window.thunder.request({ method, params })` supports:

| Method | Params | Result |
| --- | --- | --- |
| `thunder_requestAccounts` | none | `[address]` after the user connects the site |
| `thunder_accounts` | none | `[address]`, or `[]` if not connected or locked |
| `thunder_sendTransaction` | `{ to, value, function? }` | transaction hash |

`value` is a decimal string in nano-THDR (1 THDR = 10^9). `function` names a
contract function to call. The user approves every transaction in a separate
window, and each site can have one request waiting at a time.
