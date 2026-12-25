// split: No schedule is said, so the compiler shares the loop out by the threads' numbers.
#include "work.h"
#define N 600
double out[N];
int who[N];

int main(void) {
    int wrong = 0, threads = 0;
    #pragma omp parallel for
    for (int i = 0; i < N; i++) {
        out[i] = work(i), who[i] = omp_get_thread_num();
        if (i == 0) threads = omp_get_num_threads();
    }
    for (int i = 1; i < N; i++) wrong += who[i] < who[i - 1];
    wrong += who[N - 1] != threads - 1;
    #pragma omp parallel for schedule(static, 7) collapse(2)
    for (int i = 0; i < N / 20; i++)
        for (int k = 0; k < 20; k++) out[i * 20 + k] += work(i * k);
    printf("%lx %d\n", mix(0, out, sizeof out), wrong);
}
