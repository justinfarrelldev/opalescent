package main

import (
	"context"
	"fmt"
	"os"
	"runtime"
	"sync"
	"sync/atomic"
	"time"
)

const (
	maxParkedTimers = 100_000
	maxCancelDepth  = 128
	parkDuration    = 60 * time.Second
	probeDelay      = time.Millisecond
	probeCount      = 8
)

func parkedTimers(count int64) (int64, time.Duration) {
	stop := make(chan struct{})
	var parked, joined sync.WaitGroup
	var stopped atomic.Int64
	parked.Add(int(count))
	joined.Add(int(count))
	for i := int64(0); i < count; i++ {
		go func() {
			defer joined.Done()
			timer := time.NewTimer(parkDuration)
			parked.Done()
			select {
			case <-stop:
				if timer.Stop() {
					stopped.Add(1)
				}
			case <-timer.C:
			}
		}()
	}
	parked.Wait()
	start := time.Now()
	time.Sleep(probeDelay)
	probeWait := time.Since(start)
	close(stop)
	joined.Wait()
	return stopped.Load(), probeWait
}

func cancelBranch(parent context.Context, depth, id int64, ready, cleaned chan<- int64) {
	ctx, cancel := context.WithCancel(parent)
	defer func() { cleaned <- id }()
	defer cancel()
	if depth == 0 {
		timer := time.NewTimer(parkDuration)
		ready <- id
		select {
		case <-ctx.Done():
			if !timer.Stop() {
				id = 0
			}
		case <-timer.C:
			id = 0
		}
		return
	}
	ready <- id
	sibling := make(chan struct{})
	go func() {
		defer close(sibling)
		cancelBranch(ctx, 0, 2*depth, ready, cleaned)
	}()
	cancelBranch(ctx, depth-1, 2*depth-1, ready, cleaned)
	<-sibling
}

func cancelTree(depth int64) (int64, time.Duration) {
	nodes := 2*depth + 1
	ready := make(chan int64, nodes)
	cleaned := make(chan int64, nodes)
	root := make(chan struct{})
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	go func() {
		defer close(root)
		cancelBranch(ctx, depth, nodes, ready, cleaned)
	}()
	for i := int64(0); i < nodes; i++ {
		<-ready
	}
	started := time.Now()
	cancel()
	<-root
	latency := time.Since(started)
	close(cleaned)
	seen := make([]bool, nodes+1)
	var total int64
	for id := range cleaned {
		if id < 1 || id > nodes || seen[id] {
			return -1, latency
		}
		seen[id] = true
		total += id
	}
	return total, latency
}

func mixedFairness(messages int64) (int64, []int64, []time.Duration) {
	queue := make(chan int64, 1)
	armed := make(chan struct{})
	var producers sync.WaitGroup
	var starts [probeCount]time.Time
	producers.Add(2)
	go func() {
		defer producers.Done()
		for i := range starts {
			starts[i] = time.Now()
			timer := time.NewTimer(probeDelay)
			if i == 0 {
				close(armed)
			}
			<-timer.C
			queue <- -int64(i + 1)
		}
	}()
	<-armed
	go func() {
		defer producers.Done()
		sendValues(queue, messages)
	}()
	go func() {
		producers.Wait()
		close(queue)
	}()
	positions := make([]int64, 0, probeCount)
	waits := make([]time.Duration, 0, probeCount)
	var received, total int64
	ordered := true
	for value := range queue {
		if value > 0 {
			received++
			ordered = ordered && value == received
			total += value * received
		} else {
			index := len(positions)
			if index >= probeCount || value != -int64(index+1) {
				ordered = false
				continue
			}
			// Receiving the probe synchronizes with its producer's timestamp write.
			waits = append(waits, time.Since(starts[index]))
			total -= value
			positions = append(positions, received)
		}
	}
	if !ordered || received != messages || len(positions) != probeCount {
		return -1, nil, waits
	}
	return total, positions, waits
}

func runPressure(name string, count int64) {
	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	started := time.Now()
	var checksum int64
	var positions []int64
	var waits []time.Duration
	switch name {
	case "parked-timers":
		if count > maxParkedTimers {
			os.Exit(2)
		}
		total, probeWait := parkedTimers(count)
		checksum, waits = total, []time.Duration{probeWait}
	case "cancel-tree":
		if count > maxCancelDepth {
			os.Exit(2)
		}
		total, cancelWait := cancelTree(count)
		checksum, waits = total, []time.Duration{cancelWait}
	case "mixed-fairness":
		checksum, positions, waits = mixedFairness(count)
	default:
		os.Exit(2)
	}
	elapsed := time.Since(started)
	runtime.ReadMemStats(&after)
	fmt.Printf("%d %d\n", count, checksum)
	if positions != nil {
		fmt.Print("probes")
		for _, position := range positions {
			fmt.Printf(" %d", position)
		}
		fmt.Println()
	}
	fmt.Printf("runtime %d %d %d\n", elapsed.Nanoseconds(), after.Mallocs-before.Mallocs, after.TotalAlloc-before.TotalAlloc)
	fmt.Print("latency")
	for _, wait := range waits {
		fmt.Printf(" %d", wait.Nanoseconds())
	}
	fmt.Println()
}
