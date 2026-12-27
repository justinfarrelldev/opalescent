// The Go side of the local structured-async comparison. It uses only the standard library.
package main

import (
	"fmt"
	"os"
	"runtime"
	"strconv"
)

func suspendOnce(value int64) int64 {
	runtime.Gosched()
	return value
}

func directAwait(iterations int64) int64 {
	var total int64
	for index := int64(1); index <= iterations; index++ {
		total += suspendOnce(index)
	}
	return total
}

func start(value int64) <-chan int64 {
	result := make(chan int64, 1)
	go func() {
		result <- suspendOnce(value)
	}()
	return result
}

func startJoin(iterations int64) int64 {
	var total int64
	for round := int64(0); round < iterations; round++ {
		first := start(2*round + 1)
		second := start(2*round + 2)
		left, right := <-first, <-second
		total += left + 2*right
	}
	return total
}

func sendValues(queue chan<- int64, messages int64) {
	for value := int64(1); value <= messages; value++ {
		queue <- value
	}
}

func boundedChannel(messages int64) int64 {
	queue := make(chan int64, 1)
	done := make(chan struct{})
	go func() {
		defer close(done)
		defer close(queue)
		sendValues(queue, messages)
	}()
	var total int64
	index, ordered := int64(1), true
	for value := range queue {
		if value != index {
			ordered = false
		}
		total += value * index
		index++
	}
	<-done
	if !ordered || index != messages+1 {
		return -1
	}
	return total
}

func main() {
	if len(os.Args) != 3 {
		os.Exit(2)
	}
	iterations, err := strconv.ParseInt(os.Args[2], 10, 64)
	if err != nil || iterations < 1 || iterations > 1_000_000 {
		os.Exit(2)
	}
	var checksum int64
	switch os.Args[1] {
	case "direct-await":
		checksum = directAwait(iterations)
	case "start-join":
		checksum = startJoin(iterations)
	case "bounded-channel":
		checksum = boundedChannel(iterations)
	default:
		runPressure(os.Args[1], iterations)
		return
	}
	fmt.Printf("%d %d\n", iterations, checksum)
}
