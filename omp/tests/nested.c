// split: Regions inside of the region. Each has one thread, as it is without asking for more.
#include "work.h"
#define N 300
double out[N], sums[N];

static double inside(int i) {
    double sum = 0;
    #pragma omp parallel for schedule(dynamic) reduction(+ : sum)
    for (int k = 0; k < 2; k++) sum += work(i + k);
    #pragma omp parallel
    {
        #pragma omp for schedule(guided)
        for (int k = 1; k < 4; k++) {
            #pragma omp atomic
            sum += k * omp_get_num_threads();
        }
        #pragma omp single
        sum += 1;
        #pragma omp barrier
    }
    return sum;
}

int main(void) {
    #pragma omp parallel for schedule(dynamic)
    for (int i = 0; i < N; i++) out[i] = inside(i);
    #pragma omp parallel for
    for (int i = 0; i < N; i++) sums[i] = inside(i);
    printf("%lx %lx\n", mix(0, out, sizeof out), mix(0, sums, sizeof sums));
}
