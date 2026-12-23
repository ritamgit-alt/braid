// split: Regions with things of their own around the loop: memory for each thread, and numbers without signs.
#include "work.h"
#define N 600
double out[N];
long scratch[64];

int main(void) {
    #pragma omp parallel
    {
        double *mine = malloc(1000 * sizeof *mine);
        for (int k = 0; k < 1000; k++) mine[k] = k;
        #pragma omp for schedule(dynamic, 4) nowait
        for (unsigned long i = 0; i < N; i++) {
            mine[i] = work(i);
            out[i] = mine[i] + mine[N + i / 2];
        }
        free(mine);
    }
    #pragma omp parallel for schedule(dynamic) firstprivate(scratch)
    for (unsigned long i = N; i > 0; i -= 3) {
        scratch[i % 64]++;
        out[i - 1] += work(i) + (scratch[i % 64] > 0);
    }
    printf("%lx %ld\n", mix(0, out, sizeof out), scratch[1]);
}
