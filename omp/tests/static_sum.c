// changes a local variable: A sum over threads that the compiler shares the loop out to. It is right, but not faster.
#include "work.h"
#define N 600

int main(void) {
    double sum = 0;
    #pragma omp parallel for reduction(+ : sum)
    for (int i = 0; i < N; i++) sum += floor(1000 * work(i));
    printf("%.17g\n", sum);
}
