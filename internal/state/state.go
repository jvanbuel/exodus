// Package state persists migration choices and progress in <root>/.exodus/state.yaml.
package state

import (
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"time"

	"gopkg.in/yaml.v3"
)

// Status of a vendor migration.
type Status string

const (
	Todo       Status = "todo"
	InProgress Status = "in-progress"
	Done       Status = "done"
	Skipped    Status = "skipped"
)

// Statuses in cycle order.
var Statuses = []Status{Todo, InProgress, Done, Skipped}

// Next returns the next status in the cycle.
func (s Status) Next() Status {
	for i, st := range Statuses {
		if st == s {
			return Statuses[(i+1)%len(Statuses)]
		}
	}
	return Todo
}

// Valid reports whether s is a known status.
func (s Status) Valid() bool {
	for _, st := range Statuses {
		if st == s {
			return true
		}
	}
	return false
}

// Choice records the selected alternative and progress for a vendor.
type Choice struct {
	Alternative string    `yaml:"alternative,omitempty"`
	Status      Status    `yaml:"status"`
	Notes       string    `yaml:"notes,omitempty"`
	UpdatedAt   time.Time `yaml:"updated_at"`
}

// State is the persisted exodus state for a project.
type State struct {
	Version int                `yaml:"version"`
	Choices map[string]*Choice `yaml:"choices"`
	path    string
}

// Dir returns the exodus working directory for a root.
func Dir(root string) string { return filepath.Join(root, ".exodus") }

// Load reads the state for root, returning an empty state if none exists.
func Load(root string) (*State, error) {
	p := filepath.Join(Dir(root), "state.yaml")
	s := &State{Version: 1, Choices: map[string]*Choice{}, path: p}
	data, err := os.ReadFile(p)
	if errors.Is(err, fs.ErrNotExist) {
		return s, nil
	}
	if err != nil {
		return nil, err
	}
	if err := yaml.Unmarshal(data, s); err != nil {
		return nil, err
	}
	if s.Choices == nil {
		s.Choices = map[string]*Choice{}
	}
	s.path = p
	return s, nil
}

// Save writes the state to disk.
func (s *State) Save() error {
	if err := os.MkdirAll(filepath.Dir(s.path), 0o755); err != nil {
		return err
	}
	data, err := yaml.Marshal(s)
	if err != nil {
		return err
	}
	return os.WriteFile(s.path, data, 0o644)
}

// Path of the state file.
func (s *State) Path() string { return s.path }

// Get returns the choice for a vendor (zero value Todo if unset).
func (s *State) Get(vendorID string) Choice {
	if c, ok := s.Choices[vendorID]; ok && c != nil {
		if c.Status == "" {
			c.Status = Todo
		}
		return *c
	}
	return Choice{Status: Todo}
}

func (s *State) upsert(vendorID string) *Choice {
	c, ok := s.Choices[vendorID]
	if !ok || c == nil {
		c = &Choice{Status: Todo}
		s.Choices[vendorID] = c
	}
	c.UpdatedAt = time.Now().UTC().Truncate(time.Second)
	return c
}

// SetAlternative records the chosen alternative.
func (s *State) SetAlternative(vendorID, alt string) { s.upsert(vendorID).Alternative = alt }

// SetStatus records the migration status.
func (s *State) SetStatus(vendorID string, st Status) { s.upsert(vendorID).Status = st }

// SetNotes records free-form notes.
func (s *State) SetNotes(vendorID, notes string) { s.upsert(vendorID).Notes = notes }
