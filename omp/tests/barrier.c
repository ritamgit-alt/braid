// it uses a barrier: The second loop needs all of the first one's results, and each copy would have only its own.
#include "work.h"
#define N 600
double a[N], b[N];

int main(void) {
    #pragma omp parallel
    {
        #pragma omp for schedule(dynamic)
        for (int i = 0; i < N; i++) a[i] = work(i);
        #pragma omp for schedule(dynamic)
        for (int i = 0; i < N; i++) b[i] = a[N - 1 - i] + work(i);
    }
    printf("%lx\n", mix(0, b, sizeof b));
}
