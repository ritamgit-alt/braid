// changes the global variable shared_count: Threads can add to one number at the same time, and copies can not.
#include "work.h"
#define N 600
long shared_count;
double out[N];

int main(void) {
    #pragma omp parallel for schedule(dynamic)
    for (int i = 0; i < N; i++) {
        out[i] = work(i);
        #pragma omp atomic
        shared_count += i;
    }
    printf("%ld %lx\n", shared_count, mix(0, out, sizeof out));
}
