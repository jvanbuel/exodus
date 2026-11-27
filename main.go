// Command exodus helps you migrate from US vendors to European alternatives.
package main

import (
	"fmt"
	"os"

	"github.com/jvanbuel/exodus/internal/cli"
)

func main() {
	if err := cli.New().Execute(); err != nil {
		fmt.Fprintln(os.Stderr, "exodus:", err)
		os.Exit(1)
	}
}
