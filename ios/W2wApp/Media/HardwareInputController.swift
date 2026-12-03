import Foundation
import GameController
import W2wCoreKit

/// Hardware `GCKeyboard`, `GCMouse`, and `GCController` bridge for iPadOS & iOS external peripherals.
/// Maps USB HID usages directly into w2w `KeyState6Kro` + `GamingInputPacket` (W2I) or TCP `ControlMessage`.
public final class HardwareInputController: @unchecked Sendable {
    private var kro = KeyState6Kro()
    private var modifiersMask: UInt8 = 0
    private var mouseButtonsMask: UInt8 = 0
    private var observers: [NSObjectProtocol] = []

    public var onKeyInput: ((_ hidUsage: UInt8, _ winVk: UInt32, _ pressed: Bool, _ modifiers: UInt8, _ activeCount: UInt8, _ activeKeys: [UInt8]) -> Void)?
    public var onMouseRel: ((_ dx: Int32, _ dy: Int32, _ buttonsMask: UInt8, _ changedMask: UInt8, _ wheelV: Int16, _ wheelH: Int16) -> Void)?
    public var onGamepadState: ((_ buttons: UInt16, _ lt: UInt8, _ rt: UInt8, _ lx: Int16, _ ly: Int16, _ rx: Int16, _ ry: Int16) -> Void)?

    public init() {}

    deinit {
        stop()
    }

    public func start() {
        stop()

        if let keyboard = GCKeyboard.coalesced {
            attachKeyboard(keyboard)
        }
        for mouse in GCMouse.mice() {
            attachMouse(mouse)
        }
        for controller in GCController.controllers() {
            attachGamepad(controller)
        }

        let nc = NotificationCenter.default
        observers.append(nc.addObserver(forName: .GCKeyboardDidConnect, object: nil, queue: .main) { [weak self] note in
            if let kb = note.object as? GCKeyboard {
                self?.attachKeyboard(kb)
            }
        })
        observers.append(nc.addObserver(forName: .GCMouseDidConnect, object: nil, queue: .main) { [weak self] note in
            if let mouse = note.object as? GCMouse {
                self?.attachMouse(mouse)
            }
        })
        observers.append(nc.addObserver(forName: .GCControllerDidConnect, object: nil, queue: .main) { [weak self] note in
            if let gp = note.object as? GCController {
                self?.attachGamepad(gp)
            }
        })
    }

    public func stop() {
        let nc = NotificationCenter.default
        for obs in observers {
            nc.removeObserver(obs)
        }
        observers.removeAll()
        GCKeyboard.coalesced?.keyboardInput?.keyChangedHandler = nil
        for mouse in GCMouse.mice() {
            mouse.mouseInput?.mouseMovedHandler = nil
            mouse.mouseInput?.leftButton.pressedChangedHandler = nil
            mouse.mouseInput?.rightButton?.pressedChangedHandler = nil
            mouse.mouseInput?.middleButton?.pressedChangedHandler = nil
            mouse.mouseInput?.scroll.valueChangedHandler = nil
        }
        _ = kro.releaseAll()
        modifiersMask = 0
        mouseButtonsMask = 0
    }

    private func attachKeyboard(_ keyboard: GCKeyboard) {
        keyboard.keyboardInput?.keyChangedHandler = { [weak self] _, _, keyCode, pressed in
            guard let self else { return }
            let rawUsage = keyCode.rawValue
            guard rawUsage >= 0 && rawUsage <= 0xFF else { return }
            let hid = UInt8(rawUsage)

            // Update modifier bitmask (bit0=Shift, bit1=Ctrl, bit2=Alt, bit3=Meta)
            switch hid {
            case 0xE1, 0xE5:
                if pressed { self.modifiersMask |= W2wProtocol.modShift } else { self.modifiersMask &= ~W2wProtocol.modShift }
            case 0xE0, 0xE4:
                if pressed { self.modifiersMask |= W2wProtocol.modCtrl } else { self.modifiersMask &= ~W2wProtocol.modCtrl }
            case 0xE2, 0xE6:
                if pressed { self.modifiersMask |= W2wProtocol.modAlt } else { self.modifiersMask &= ~W2wProtocol.modAlt }
            case 0xE3, 0xE7:
                if pressed { self.modifiersMask |= W2wProtocol.modMeta } else { self.modifiersMask &= ~W2wProtocol.modMeta }
            default:
                break
            }

            let (count, keys) = self.kro.onKey(hidUsage: hid, pressed: pressed)
            let winVk = UInt32(HidKeyMapper.hidUsageToWinVk(hid))
            self.onKeyInput?(hid, winVk, pressed, self.modifiersMask, count, keys)
        }
    }

    private func attachMouse(_ mouse: GCMouse) {
        guard let input = mouse.mouseInput else { return }
        input.mouseMovedHandler = { [weak self] _, dx, dy in
            guard let self else { return }
            // Invert Y because GCMouse uses upward-positive Y whereas desktop pointer uses downward-positive Y
            self.onMouseRel?(Int32(dx.rounded()), Int32((-dy).rounded()), self.mouseButtonsMask, 0, 0, 0)
        }
        input.leftButton.pressedChangedHandler = { [weak self] _, _, pressed in
            self?.updateMouseButton(mask: 0x01, pressed: pressed)
        }
        input.rightButton?.pressedChangedHandler = { [weak self] _, _, pressed in
            self?.updateMouseButton(mask: 0x02, pressed: pressed)
        }
        input.middleButton?.pressedChangedHandler = { [weak self] _, _, pressed in
            self?.updateMouseButton(mask: 0x04, pressed: pressed)
        }
        input.scroll.valueChangedHandler = { [weak self] _, xVal, yVal in
            guard let self else { return }
            let wheelV = Int16(clamping: Int((yVal * 120.0).rounded()))
            let wheelH = Int16(clamping: Int((xVal * 120.0).rounded()))
            if wheelV != 0 || wheelH != 0 {
                self.onMouseRel?(0, 0, self.mouseButtonsMask, 0, wheelV, wheelH)
            }
        }
    }

    private func updateMouseButton(mask: UInt8, pressed: Bool) {
        if pressed {
            mouseButtonsMask |= mask
        } else {
            mouseButtonsMask &= ~mask
        }
        onMouseRel?(0, 0, mouseButtonsMask, mask, 0, 0)
    }

    private func attachGamepad(_ controller: GCController) {
        guard let gp = controller.extendedGamepad else { return }
        gp.valueChangedHandler = { [weak self] pad, _ in
            guard let self else { return }
            var buttons: UInt16 = 0
            if pad.buttonA.isPressed { buttons |= (1 << 0) }
            if pad.buttonB.isPressed { buttons |= (1 << 1) }
            if pad.buttonX.isPressed { buttons |= (1 << 2) }
            if pad.buttonY.isPressed { buttons |= (1 << 3) }
            if pad.leftShoulder.isPressed { buttons |= (1 << 4) }
            if pad.rightShoulder.isPressed { buttons |= (1 << 5) }
            if pad.dpad.up.isPressed { buttons |= (1 << 8) }
            if pad.dpad.down.isPressed { buttons |= (1 << 9) }
            if pad.dpad.left.isPressed { buttons |= (1 << 10) }
            if pad.dpad.right.isPressed { buttons |= (1 << 11) }
            if pad.buttonMenu.isPressed { buttons |= (1 << 12) }
            if pad.buttonOptions?.isPressed == true { buttons |= (1 << 13) }

            let lt = UInt8(clamping: Int((pad.leftTrigger.value * 255.0).rounded()))
            let rt = UInt8(clamping: Int((pad.rightTrigger.value * 255.0).rounded()))
            let lx = Int16(clamping: Int((pad.leftThumbstick.xAxis.value * 32767.0).rounded()))
            let ly = Int16(clamping: Int((pad.leftThumbstick.yAxis.value * 32767.0).rounded()))
            let rx = Int16(clamping: Int((pad.rightThumbstick.xAxis.value * 32767.0).rounded()))
            let ry = Int16(clamping: Int((pad.rightThumbstick.yAxis.value * 32767.0).rounded()))
            self.onGamepadState?(buttons, lt, rt, lx, ly, rx, ry)
        }
    }
}
