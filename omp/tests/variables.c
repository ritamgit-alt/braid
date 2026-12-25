// split: Variables of which each thread has its own. They keep their values from one region to the next.
#include "work.h"
#define N 300
double sum, all;
int calls = 7;
#pragma omp threadprivate(sum, calls)

int main(void) {
    int wrong = 0;
    // Short regions are left to real threads from the second round on, and the long one is not.
    for (int round = 0; round < 3; round++) {
        double before = all, together = 0;
        #pragma omp parallel reduction(+ : wrong)
        {
            wrong += calls != 7 + (round > 0 ? round + omp_get_thread_num() : 0);
            sum = 0;
        }
        #pragma omp parallel
        {
            #pragma omp for
            for (int i = 0; i < N; i++) sum += floor(1000 * work(i));
            if (round == 0) calls += omp_get_thread_num();
            #pragma omp barrier
            calls++;
            #pragma omp critical
            all += sum;
        }
        #pragma omp parallel reduction(+ : together)
        together += sum;
        wrong += together != all - before;
    }
    calls = 1000;
    #pragma omp parallel copyin(calls) reduction(+ : wrong)
    wrong += calls != 1000;
    printf("%.17g %d\n", all, wrong);
}
