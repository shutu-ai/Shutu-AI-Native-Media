// CallbackBudget -- the MF RequestSample callback budget as a single definition.
//
// Why a dedicated header (M1-T6, goal sec 6): the whole-callback over-budget
// counter was first written inline as `ms * 10000000ULL` -- the 100 ns-per-second
// factor -- turning the 10 ms budget into 100 ms. The very callbacks it existed
// to count (15-33 ms placeholder serves, measured on the real machine) would have
// gone uncounted. A unit conversion must have exactly one definition and one test.

#ifndef SHUTU_CALLBACK_BUDGET_H
#define SHUTU_CALLBACK_BUDGET_H

#include <cstdint>

namespace shutu_ipc {

// Nanoseconds per millisecond.
constexpr uint64_t kNsPerMs = 1000000ULL;

// Hard budget of one RequestSample callback (task field 5-4; goal sec 6).
constexpr uint32_t kCallbackBudgetMs = 10;

// The same budget in nanoseconds.
constexpr uint64_t kCallbackBudgetNs = static_cast<uint64_t>(kCallbackBudgetMs) * kNsPerMs;

// True when a whole-callback span is STRICTLY longer than the budget.
constexpr bool ExceedsCallbackBudget(uint64_t span_ns,
                                     uint32_t budget_ms = kCallbackBudgetMs) noexcept {
    return span_ns > static_cast<uint64_t>(budget_ms) * kNsPerMs;
}

}  // namespace shutu_ipc

#endif  // SHUTU_CALLBACK_BUDGET_H
