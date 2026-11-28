package oog

import (
	"context"
	"crypto/cipher"
	"fmt"
	"math/big"
	"net"
	"strconv"
	"time"

	"golang.org/x/crypto/blowfish"
)

var loginInitKey = []byte{0x6b, 0x60, 0xcb, 0x5b, 0x82, 0xce, 0x90, 0xb1, 0xcc, 0x2b, 0x6c, 0x55, 0x6c, 0x6c, 0x6c, 0x6c}

type loginResult struct {
	gameAddress string
	loginKeys   [2]uint32
	playKeys    [2]uint32
}

func dial(ctx context.Context, address string, timeout time.Duration) (net.Conn, error) {
	dialer := net.Dialer{Timeout: timeout}
	connection, err := dialer.DialContext(ctx, "tcp", address)
	if err != nil {
		return nil, err
	}
	if err := connection.SetDeadline(time.Now().Add(timeout)); err != nil {
		connection.Close()
		return nil, err
	}
	return connection, nil
}

func login(ctx context.Context, profile Profile, account, password string) (loginResult, error) {
	var result loginResult
	connection, err := dial(ctx, profile.LoginAddress, profile.Timeout)
	if err != nil {
		return result, err
	}
	defer connection.Close()
	cancel := context.AfterFunc(ctx, func() { connection.Close() })
	defer cancel()
	initial, err := readFrame(connection)
	if err != nil {
		return result, fmt.Errorf("ожидание Init: %w", err)
	}
	revision, err := decodeLoginInit(initial)
	if err != nil {
		return result, err
	}
	if revision != 0xc621 {
		return result, fmt.Errorf("неподдерживаемый протокол сервера входа")
	}
	sessionCipher, err := blowfish.NewCipher(initial[153:169])
	if err != nil {
		return result, err
	}
	send := func(body []byte) error {
		size := (len(body)+4)/8*8 + 8
		raw := make([]byte, size)
		copy(raw, body)
		le.PutUint32(raw[size-4:], checksum(raw[:size-4]))
		for offset := 0; offset < len(raw); offset += 8 {
			sessionCipher.Encrypt(raw[offset:offset+8], raw[offset:offset+8])
		}
		return writeFrame(connection, raw)
	}
	receive := func(opcode byte, minimum int) ([]byte, error) {
		raw, err := readFrame(connection)
		if err != nil {
			return nil, err
		}
		if len(raw) < 8 || len(raw)%8 != 0 {
			return nil, fmt.Errorf("некорректная длина ответа сервера входа")
		}
		decryptBlocks(sessionCipher, raw)
		if checksum(raw[:len(raw)-4]) != le.Uint32(raw[len(raw)-4:]) {
			return nil, fmt.Errorf("контрольная сумма ответа не совпала")
		}
		payload := raw[:len(raw)-4]
		if payload[0] != opcode || len(payload) < minimum {
			return nil, fmt.Errorf("ожидалось сообщение 0x%02x, получено 0x%02x", opcode, payload[0])
		}
		return payload, nil
	}
	if err := send(appendWords([]byte{0x07}, le.Uint32(initial[1:]), 0, 0, 0, 0)); err != nil {
		return result, err
	}
	if _, err := receive(0x0b, 5); err != nil {
		return result, fmt.Errorf("согласование входа: %w", err)
	}
	auth, err := credentialBlock(initial[9:137], account, password)
	if err != nil {
		return result, err
	}
	if err := send(auth); err != nil {
		return result, err
	}
	authenticated, err := receive(0x03, 9)
	if err != nil {
		return result, fmt.Errorf("сервер не подтвердил авторизацию: %w", err)
	}
	result.loginKeys = [2]uint32{le.Uint32(authenticated[1:]), le.Uint32(authenticated[5:])}
	if err := send(appendWords([]byte{0x05}, result.loginKeys[:]...)); err != nil {
		return result, err
	}
	list, err := receive(0x04, 3)
	if err != nil {
		return result, fmt.Errorf("список серверов: %w", err)
	}
	result.gameAddress, err = gameAddress(list, profile.ServerID)
	if err != nil {
		return result, err
	}
	selectServer := appendWords([]byte{0x02}, result.loginKeys[:]...)
	if err := send(append(selectServer, profile.ServerID)); err != nil {
		return result, err
	}
	play, err := receive(0x07, 9)
	if err != nil {
		return result, fmt.Errorf("сервер не подтвердил выбор мира: %w", err)
	}
	result.playKeys = [2]uint32{le.Uint32(play[1:]), le.Uint32(play[5:])}
	return result, nil
}

func decryptBlocks(block cipher.Block, body []byte) {
	for offset := 0; offset < len(body); offset += 8 {
		block.Decrypt(body[offset:offset+8], body[offset:offset+8])
	}
}

// ProbeLoginInit читает приветствие сервера входа без отправки пакетов.
func ProbeLoginInit(ctx context.Context, address string, timeout time.Duration) (uint32, error) {
	connection, err := dial(ctx, address, timeout)
	if err != nil {
		return 0, err
	}
	defer connection.Close()
	cancel := context.AfterFunc(ctx, func() { connection.Close() })
	defer cancel()
	body, err := readFrame(connection)
	if err != nil {
		return 0, err
	}
	return decodeLoginInit(body)
}

func decodeLoginInit(body []byte) (uint32, error) {
	if len(body) < 177 || len(body)%8 != 0 {
		return 0, fmt.Errorf("неподдерживаемый размер Init")
	}
	static, err := blowfish.NewCipher(loginInitKey)
	if err != nil {
		return 0, err
	}
	decryptBlocks(static, body)
	accumulator := le.Uint32(body[len(body)-8:])
	for offset := len(body) - 12; offset >= 4; offset -= 4 {
		word := le.Uint32(body[offset:]) ^ accumulator
		accumulator -= word
		le.PutUint32(body[offset:], word)
	}
	if body[0] != 0 {
		return 0, fmt.Errorf("кадр не распознан как Init стандартного профиля")
	}
	return le.Uint32(body[5:]), nil
}

func checksum(raw []byte) uint32 {
	var sum uint32
	for offset := 0; offset < len(raw); offset += 4 {
		sum ^= le.Uint32(raw[offset:])
	}
	return sum
}

func credentialBlock(scrambled []byte, account, password string) ([]byte, error) {
	modulus := append([]byte(nil), scrambled...)
	for index := range 64 {
		modulus[64+index] ^= modulus[index]
	}
	for index := range 4 {
		modulus[0x0d+index] ^= modulus[0x34+index]
	}
	for index := range 64 {
		modulus[index] ^= modulus[64+index]
	}
	for index := range 4 {
		modulus[index], modulus[0x4d+index] = modulus[0x4d+index], modulus[index]
	}
	public := new(big.Int).SetBytes(modulus)
	if public.BitLen() != 1024 || public.Bit(0) == 0 {
		return nil, fmt.Errorf("некорректный ключ сервера входа")
	}
	raw := make([]byte, 128)
	copy(raw[0x5e:], account)
	copy(raw[0x6c:], password)
	block := new(big.Int).SetBytes(raw)
	clear(raw)
	block.Exp(block, big.NewInt(65537), public)
	packet := make([]byte, 129)
	block.FillBytes(packet[1:])
	return packet, nil
}

func gameAddress(list []byte, id byte) (string, error) {
	const width = 21
	if len(list) < 3 || len(list)-3 < int(list[1])*width {
		return "", fmt.Errorf("неполный список серверов")
	}
	for index := range int(list[1]) {
		entry := list[3+index*width:][:width]
		if entry[0] != id {
			continue
		}
		port := le.Uint32(entry[5:])
		if entry[15] == 0 || port == 0 || port > 65535 {
			return "", fmt.Errorf("выбранный сервер недоступен")
		}
		host := net.IP(entry[1:5])
		return net.JoinHostPort(host.String(), strconv.Itoa(int(port))), nil
	}
	return "", fmt.Errorf("сервер %d отсутствует в списке", id)
}
