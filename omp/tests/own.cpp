// split: What C++ programs often have for each thread: a generator of random numbers, and room to work in.
#include "work.h"
#include <random>
#include <string>
#include <vector>

struct Room {
    std::vector<double> numbers;
    std::string name = "a text that is too long to be stored in the object itself";
    long uses = 0;
};
thread_local std::mt19937_64 dice(1);
thread_local Room room;

static double one(int i) {
    dice.seed(i);
    room.numbers.assign(1000, 0);
    for (double &number : room.numbers) number = std::uniform_real_distribution<>()(dice);
    room.uses++;
    double sum = work(i);
    for (double number : room.numbers) sum += number;
    return sum + room.name.size();
}

int main() {
    const int n = 600;
    std::vector<double> out(n);
    long uses = 0;
    #pragma omp parallel for schedule(dynamic)
    for (int i = 0; i < n; i++) out[i] = one(i);
    #pragma omp parallel for
    for (int i = 0; i < n; i++) out[i] += one(i);
    #pragma omp parallel reduction(+ : uses)
    uses += room.uses;
    printf("%lx %ld\n", mix(0, out.data(), n * sizeof(double)), uses);
}
