// split: Sections, which are different work for each thread, and a value that one thread gives to all.
#include "work.h"
double parts[8];

static double much(int from) {
    double sum = 0;
    for (int i = 0; i < 100; i++) sum += work(from + i);
    return sum;
}

int main(void) {
    int right = 0, threads = 1;
    #pragma omp parallel sections
    {
        #pragma omp section
        parts[0] = much(0);
        #pragma omp section
        parts[1] = much(1);
        #pragma omp section
        parts[2] = much(2);
        #pragma omp section
        parts[3] = much(3);
    }
    #pragma omp parallel
    {
        double given;
        #pragma omp sections
        {
            #pragma omp section
            parts[4] = much(4) + parts[0];
            #pragma omp section
            parts[5] = much(5) + parts[1];
            #pragma omp section
            parts[6] = much(6) + parts[2];
            #pragma omp section
            parts[7] = much(7) + parts[3];
        }
        #pragma omp single copyprivate(given)
        given = parts[4] + parts[7];
        #pragma omp for schedule(static, 1) reduction(+ : right)
        for (int i = 0; i < omp_get_num_threads(); i++) right += given == parts[4] + parts[7];
        #pragma omp single
        threads = omp_get_num_threads();
    }
    printf("%lx %d\n", mix(0, parts, sizeof parts), right == threads);
}
