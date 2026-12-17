#include <atomic>
#include <cstdint>
#include <thread>
#include <vector>

// One shared literal, used both by a returning function and by a direct call.
#define MESSAGE "AMICE_LAZY_DECRYPT_RACE_TEST: every thread must see the complete plaintext, never a partial XOR decode."

static __attribute__((noinline)) const char* protected_message() {
    return MESSAGE;
}

static __attribute__((noinline)) std::uint64_t checksum(const char* text) {
    std::uint64_t value = 14695981039346656037ULL;
    // Even a corrupted terminator must not cause an out-of-bounds read.
    for (unsigned n = 0; n < sizeof(MESSAGE) - 1; ++n) {
        value ^= static_cast<unsigned char>(text[n]);
        value *= 1099511628211ULL;
    }
    return text[sizeof(MESSAGE) - 1] == 0 ? value : 0;
}

static __attribute__((noinline)) std::uint64_t direct_checksum() {
    return checksum(MESSAGE);
}

int main() {
    constexpr int thread_count = 16;
    constexpr int iterations = 500;
    constexpr std::uint64_t expected_checksum = 0x2b6e7653aebe138bULL;
    std::atomic<int> ready{0};
    std::atomic<bool> start{false};
    std::atomic<int> failures{0};
    std::vector<std::thread> workers;
    workers.reserve(thread_count);

    for (int i = 0; i < thread_count; ++i) {
        workers.emplace_back([&, i] {
            ready.fetch_add(1, std::memory_order_release);
            while (!start.load(std::memory_order_acquire)) {
                std::this_thread::yield();
            }
            for (int n = 0; n < iterations; ++n) {
                const auto actual = ((n + i) & 1) ? checksum(protected_message()) : direct_checksum();
                if (actual != expected_checksum) {
                    failures.fetch_add(1, std::memory_order_relaxed);
                    break;
                }
            }
        });
    }

    while (ready.load(std::memory_order_acquire) != thread_count) {
        std::this_thread::yield();
    }
    start.store(true, std::memory_order_release);

    for (auto& worker : workers) {
        worker.join();
    }
    return failures.load(std::memory_order_relaxed) == 0 ? 0 : 1;
}
