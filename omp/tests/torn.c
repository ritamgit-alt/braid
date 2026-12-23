// changes the global variable total: Copies that add to one number can change different bytes of it. That must be seen.
#include "work.h"
#define N 600
double total = 1, out[N];

int main(void) {
    #pragma omp parallel for schedule(static, 1) num_threads(4)
    for (int i = 0; i < N; i++) {
        out[i] = work(i);
        // One is large, which changes the high bytes, and one small, which changes the low ones.
        double part = i == 599 ? 1.0 : i == 598 ? 0x1p-50 : 0;
        if (part) {
            #pragma omp atomic
            total += part;
        }
    }
    printf("%a %lx\n", total, mix(0, out, sizeof out));
}
