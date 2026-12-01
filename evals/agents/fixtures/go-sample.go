package documents

import (
	"context"
	"fmt"
)

type Store struct {
	items map[string]string
}

func (s Store) Get(ctx context.Context, id string) (string, error) {
	value, ok := s.items[id]
	if !ok {
		return "", fmt.Errorf("missing")
	}
	return value, nil
}

func (s Store) Save(id, value string) error {
	s.items[id] = value
	return nil
}
