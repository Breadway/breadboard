package main

import "container/list"

// fifo is a map that remembers insertion order, for bounded caches that evict
// the oldest entry. It is not safe for concurrent use.
type fifo[V any] struct {
	order   *list.List
	entries map[string]*list.Element
}

type fifoEntry[V any] struct {
	key   string
	value V
}

func newFifo[V any]() *fifo[V] {
	return &fifo[V]{list.New(), map[string]*list.Element{}}
}

func (f *fifo[V]) len() int { return len(f.entries) }

func (f *fifo[V]) get(key string) (V, bool) {
	if e, ok := f.entries[key]; ok {
		return e.Value.(*fifoEntry[V]).value, true
	}
	var zero V
	return zero, false
}

func (f *fifo[V]) set(key string, value V) {
	if e, ok := f.entries[key]; ok {
		e.Value.(*fifoEntry[V]).value = value
		return
	}
	f.entries[key] = f.order.PushBack(&fifoEntry[V]{key, value})
}

func (f *fifo[V]) delete(key string) {
	if e, ok := f.entries[key]; ok {
		f.order.Remove(e)
		delete(f.entries, key)
	}
}

func (f *fifo[V]) dropOldest() {
	if e := f.order.Front(); e != nil {
		f.delete(e.Value.(*fifoEntry[V]).key)
	}
}

func (f *fifo[V]) deleteIf(match func(V) bool) {
	for e := f.order.Front(); e != nil; {
		next := e.Next()
		if entry := e.Value.(*fifoEntry[V]); match(entry.value) {
			f.delete(entry.key)
		}
		e = next
	}
}
