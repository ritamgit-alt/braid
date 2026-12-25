// a thread waits for another one in a loop of its own: The last thread is the first one whose turn it is.
#include "work.h"
#define N 100

int main(void) {
    double sum = 0;
    int turn = 0;
    #pragma omp parallel num_threads(4)
    {
        int me = omp_get_num_threads() - 1 - omp_get_thread_num(), now;
        double mine = 0;
        for (int i = 0; i < N; i++) mine += work(i + me);
        do {
            #pragma omp atomic read
            now = turn;
        } while (now != me);
        sum = sum / 2 + mine;
        #pragma omp atomic write
        turn = me + 1;
    }
    printf("%.17g\n", sum);
}
