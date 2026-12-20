export class TargetError extends Error {
    code;
    hint;
    candidates;
    matches_n;
    constructor(info){
        super(info.message);
        this.name = 'TargetError';
        this.code = info.code;
        this.hint = info.hint;
        this.candidates = info.candidates;
        this.matches_n = info.matches_n;
    }
    toJSON() {
        return {
            code: this.code,
            message: this.message,
            hint: this.hint,
            ...this.candidates && {
                candidates: this.candidates
            },
            ...this.matches_n !== undefined && {
                matches_n: this.matches_n
            }
        };
    }
}


//# sourceURL=browser/target-errors.ts