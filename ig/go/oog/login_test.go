package oog

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/rsa"
	"fmt"
	"math/big"
	"net"
	"testing"
	"time"

	"golang.org/x/crypto/blowfish"
)

func TestLoginTCP(t *testing.T) {
	listener, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	key, err := rsa.GenerateKey(rand.Reader, 1024)
	if err != nil {
		t.Fatal(err)
	}
	served := make(chan error, 1)
	go func() {
		connection, err := listener.Accept()
		if err != nil {
			served <- err
			return
		}
		defer connection.Close()
		if err := connection.SetDeadline(time.Now().Add(4 * time.Second)); err != nil {
			served <- err
			return
		}
		served <- serveLoginFixture(connection, key)
	}()
	result, err := login(context.Background(), Profile{
		LoginAddress: listener.Addr().String(), ServerID: 3, Timeout: 4 * time.Second,
	}, "fixture", "test-password")
	if err != nil {
		t.Fatal(err)
	}
	if err := <-served; err != nil {
		t.Fatal(err)
	}
	if result.gameAddress != "127.0.0.1:7777" || result.loginKeys != ([2]uint32{11, 12}) ||
		result.playKeys != ([2]uint32{21, 22}) {
		t.Fatal("не совпали адрес или ключи подтверждённой сессии")
	}
}

func serveLoginFixture(connection net.Conn, key *rsa.PrivateKey) error {
	initial := make([]byte, 184)
	le.PutUint32(initial[1:], 42)
	le.PutUint32(initial[5:], 0xc621)
	modulus := key.N.FillBytes(make([]byte, 128))
	for i := range 4 {
		modulus[i], modulus[0x4d+i] = modulus[0x4d+i], modulus[i]
	}
	for i := range 64 {
		modulus[i] ^= modulus[64+i]
	}
	for i := range 4 {
		modulus[0x0d+i] ^= modulus[0x34+i]
	}
	for i := range 64 {
		modulus[64+i] ^= modulus[i]
	}
	copy(initial[9:137], modulus)
	sessionKey := []byte("0123456789abcdef")
	copy(initial[153:], sessionKey)
	var accumulator uint32 = 12345
	for i := 4; i < len(initial)-8; i += 4 {
		word := le.Uint32(initial[i:])
		accumulator += word
		le.PutUint32(initial[i:], word^accumulator)
	}
	le.PutUint32(initial[len(initial)-8:], accumulator)
	static, _ := blowfish.NewCipher(loginInitKey)
	for i := 0; i < len(initial); i += 8 {
		static.Encrypt(initial[i:i+8], initial[i:i+8])
	}
	if err := writeFrame(connection, initial); err != nil {
		return err
	}
	dynamic, _ := blowfish.NewCipher(sessionKey)
	list := []byte{4, 1, 0, 3, 127, 0, 0, 1, 0x61, 0x1e, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0}
	exchanges := []struct {
		opcode   byte
		response []byte
	}{
		{7, appendWords([]byte{0x0b}, 42)},
		{0, appendWords([]byte{3}, 11, 12)},
		{5, list},
		{2, appendWords([]byte{7}, 21, 22)},
	}
	for _, exchange := range exchanges {
		packet, err := readFrame(connection)
		if err != nil {
			return err
		}
		if len(packet)%8 != 0 {
			return fmt.Errorf("некорректная длина кадра")
		}
		for i := 0; i < len(packet); i += 8 {
			dynamic.Decrypt(packet[i:i+8], packet[i:i+8])
		}
		var xor uint32
		for i := 0; i < len(packet); i += 4 {
			xor ^= le.Uint32(packet[i:])
		}
		if xor != 0 || packet[0] != exchange.opcode {
			return fmt.Errorf("неожиданная команда или контрольная сумма")
		}
		if exchange.opcode == 0 {
			if len(packet) < 129 {
				return fmt.Errorf("неполный кадр авторизации")
			}
			message := new(big.Int).SetBytes(packet[1:129])
			message.Exp(message, key.D, key.N)
			plain := message.FillBytes(make([]byte, 128))
			if !bytes.Equal(bytes.TrimRight(plain[94:108], "\x00"), []byte("fixture")) ||
				!bytes.Equal(bytes.TrimRight(plain[108:124], "\x00"), []byte("test-password")) {
				return fmt.Errorf("поля тестовой авторизации расположены неверно")
			}
		}
		response := make([]byte, (len(exchange.response)+11)/8*8)
		copy(response, exchange.response)
		var sum uint32
		for i := 0; i < len(response)-4; i += 4 {
			sum ^= le.Uint32(response[i:])
		}
		le.PutUint32(response[len(response)-4:], sum)
		for i := 0; i < len(response); i += 8 {
			dynamic.Encrypt(response[i:i+8], response[i:i+8])
		}
		if err := writeFrame(connection, response); err != nil {
			return err
		}
	}
	return nil
}
