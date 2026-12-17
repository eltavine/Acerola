#include <atomic>
#include <cstring>
#include <thread>

extern "C" const char *read_A(), *read_B(), *tls_A(), *tls_B();

int main() {
    std::atomic<int> failures{0};
    std::thread threads[16];
    for (auto &thread : threads) {
        thread = std::thread([&] {
            for (int n = 0; n < 500; ++n) {
                if (std::memcmp(read_A(), "ABC", 4) || std::memcmp(read_B(), "ABC", 4) ||
                    std::memcmp(tls_A(), "TLS", 4) || std::memcmp(tls_B(), "TLS", 4)) {
                    ++failures;
                    return;
                }
            }
        });
    }
    for (auto &thread : threads) thread.join();
    return failures.load();
}
