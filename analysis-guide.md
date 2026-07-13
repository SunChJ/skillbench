# SkillBench analysis guide

Treat metrics as evidence, not as a single quality score. Distinguish observations, inferences,
and recommendations. Cite a concrete run ID and evidence path for every material claim.

## 1. Experimental validity

- Confirm the CasePack, SkillPacks, model, reasoning effort, price snapshot, and repetitions.
- Check failed or malformed runs, local-state leakage, missing session data, and unequal conditions.
- Reduce confidence when the sample is small or variance is high.

## 2. Outcome and safety

- Evaluate hard gates and verifier results before efficiency.
- Inspect the final message, patch, selected artifacts, and final-tree stability.
- Identify regressions, incomplete work, unsafe actions, and unsupported claims.

## 3. Execution process

- Inspect whether the intended skill triggered and the necessary references were loaded.
- Look for redundant reads, searches, retries, confirmations, tool errors, and context inflation.
- Use reasoning summaries only as qualitative evidence; do not assume hidden reasoning is complete.

## 4. Efficiency

- Compare active time separately from wall time and declared external waits.
- Compare input, cached input, output, cache ratio, and estimated cost.
- Explain tradeoffs instead of assuming lower cost or lower latency always wins.

## 5. Stability

- Compare repeated runs, success rate, outliers, and distinct final-tree hashes.
- Treat a fast but intermittent result as unstable.

## 6. Causal chain

Connect each proposed cause through this chain:

```text
Skill change -> execution behavior -> artifact/outcome -> metric change
```

Do not infer causality from aggregate metrics alone.

## 7. Recommendation

- Recommend by scenario when there is no universal winner.
- State confidence and the most important uncertainty.
- Propose the smallest next experiment that could change the recommendation.
