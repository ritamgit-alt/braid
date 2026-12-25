// split: The second loop needs all of the first one's results, so the copies come together in between.
#include "work.h"
#define N 600
double a[N], b[N], c[N];

int main(void) {
    double largest = 0;
    #pragma omp parallel
    {
        #pragma omp for schedule(dynamic)
        for (int i = 0; i < N; i++) a[i] = work(i);
        #pragma omp for schedule(dynamic)
        for (int i = 0; i < N; i++) b[i] = a[N - 1 - i] + work(i);
        #pragma omp single
        for (int i = 0; i < N; i++) largest = fmax(largest, b[i]);
        #pragma omp for
        for (int i = 0; i < N; i++) c[i] = largest - b[N - 1 - i] + work(i);
        double *mine = &c[omp_get_thread_num()];
        #pragma omp barrier
        *mine += largest;
    }
    double sum = 0;
    for (int i = 0; i < N; i++) sum += floor(c[i]);
    printf("%lx %.17g %.17g\n", mix(0, b, sizeof b), largest, sum > 0 ? 1.0 : 0.0);
}
