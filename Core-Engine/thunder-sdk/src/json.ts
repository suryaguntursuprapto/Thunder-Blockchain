/**
 * JSON.parse that keeps large integers exact: integer literals of 16+ digits
 * (which may not fit a JS number) are returned as decimal strings.
 * Balances are u64 nano-THDR, so they regularly exceed Number.MAX_SAFE_INTEGER.
 */
export function parseJsonExact(text: string): any {
    return JSON.parse(
        text.replace(
            /"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/g,
            token => (/^-?\d{16,}$/.test(token) ? `"${token}"` : token)
        )
    );
}
