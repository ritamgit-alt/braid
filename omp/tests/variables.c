// it has variables of which each thread has its own: All threads would share the main thread's.
#include "work.h"
#define N 600
double sum, all;
#pragma omp threadprivate(sum)

int main(void) {
    #pragma omp parallel
    {
        sum = 0;
        #pragma omp for
        for (int i = 0; i < N; i++) sum += floor(1000 * work(i));
        #pragma omp critical
        all += sum;
    }
    printf("%.17g\n", all);
}
