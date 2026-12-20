function isVerbose() {
    return !!process.env.OPENCLI_VERBOSE;
}
export const log = {
    info (msg) {
        process.stderr.write(`ℹ  ${msg}\n`);
    },
    status (msg) {
        process.stderr.write(`${msg}\n`);
    },
    success (msg) {
        process.stderr.write(`${msg}\n`);
    },
    warn (msg) {
        process.stderr.write(`⚠  ${msg}\n`);
    },
    error (msg) {
        process.stderr.write(`✖  ${msg}\n`);
    },
    verbose (msg) {
        if (isVerbose()) {
            process.stderr.write(`[verbose] ${msg}\n`);
        }
    },
    debug (msg) {
        this.verbose(msg);
    },
    step (stepNum, total, op, preview = '') {
        process.stderr.write(`  [${stepNum}/${total}] ${op}${preview}\n`);
    },
    stepResult (summary) {
        process.stderr.write(`       → ${summary}\n`);
    }
};


//# sourceURL=logger.ts