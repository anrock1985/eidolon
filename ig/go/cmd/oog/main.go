package main

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/signal"
	"time"

	"example.com/lineage2/ig/oog"
)

func main() {
	var err error
	switch len(os.Args) {
	case 1:
		err = showPanel()
	case 2:
		err = runOOG(os.Args[1])
	case 3:
		if os.Args[1] != "probe-login" {
			err = fmt.Errorf("ERR-OOG-001: укажите probe-login <адрес:порт>")
			break
		}
		var revision uint32
		revision, err = oog.ProbeLoginInit(context.Background(), os.Args[2], 5*time.Second)
		if err == nil {
			fmt.Printf("login_revision=0x%08x\n", revision)
		}
	default:
		err = fmt.Errorf("ERR-OOG-001: укажите путь к одному JSON-профилю")
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

type oogSettings struct {
	Profile      string       `json:"profile"`
	LoginAddress string       `json:"login_address"`
	ServerID     byte         `json:"server_id"`
	Scenario     oog.Scenario `json:"scenario"`
}

func runOOG(path string) error {
	file, err := os.Open(path)
	if err != nil {
		return fmt.Errorf("ERR-OOG-001: %w", err)
	}
	defer file.Close()
	decoder := json.NewDecoder(file)
	decoder.DisallowUnknownFields()
	var settings oogSettings
	if err := decoder.Decode(&settings); err != nil {
		return fmt.Errorf("ERR-OOG-001: %w", err)
	}
	if settings.Profile != "acis-409" {
		return fmt.Errorf("ERR-OOG-001: доступен профиль acis-409")
	}
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt)
	defer cancel()
	profile := oog.Profile{
		LoginAddress: settings.LoginAddress, ServerID: settings.ServerID,
		Revision: 746, Timeout: 30 * time.Second,
	}
	writer := json.NewEncoder(os.Stdout)
	var outputError error
	err = oog.Run(ctx, profile, os.Getenv("L2_OOG_ACCOUNT"), os.Getenv("L2_OOG_PASSWORD"),
		settings.Scenario, func(event oog.Event) {
			if outputError == nil {
				outputError = writer.Encode(event)
				if outputError != nil {
					cancel()
				}
			}
		})
	if outputError != nil {
		return outputError
	}
	return err
}
