// it uses tasks: They are made by one thread for all others.
#include "work.h"
#define N 400
double out[N];

int main(void) {
    #pragma omp parallel
    #pragma omp single
    for (int i = 0; i < N; i++) {
        #pragma omp task
        out[i] = work(i);
    }
    printf("%lx\n", mix(0, out, sizeof out));
}
