// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// One disposable ARM64 Linux VM. No host disk, directory share, NAT or management socket.
#import <Foundation/Foundation.h>
#import <Virtualization/Virtualization.h>

@interface Watch : NSObject<VZVirtualMachineDelegate>
@end
@implementation Watch
- (void)guestDidStopVirtualMachine:(VZVirtualMachine *)vm {
    fprintf(stderr, "GUEST-STOP\n");
    exit(0);
}
- (void)virtualMachine:(VZVirtualMachine *)vm didStopWithError:(NSError *)error {
    NSLog(@"Guest error: %@", error);
    exit(1);
}
@end

static VZVirtualMachine *vm;
static Watch *watch;
int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 5 || !VZVirtualMachine.supported) return 2;
        VZLinuxBootLoader *boot = [[VZLinuxBootLoader alloc]
            initWithKernelURL:[NSURL fileURLWithPath:@(argv[1])]];
        boot.initialRamdiskURL = [NSURL fileURLWithPath:@(argv[2])];
        boot.commandLine = @"console=hvc0 earlycon rdinit=/init panic=-1 loglevel=4";
        VZVirtualMachineConfiguration *config = [VZVirtualMachineConfiguration new];
        config.bootLoader = boot;
        config.CPUCount = 2;
        config.memorySize = 1024ull * 1024 * 1024;
        config.entropyDevices = @[[[VZVirtioEntropyDeviceConfiguration alloc] init]];

        VZVirtioConsoleDeviceSerialPortConfiguration *tty = [[VZVirtioConsoleDeviceSerialPortConfiguration alloc] init];
        tty.attachment = [[VZFileHandleSerialPortAttachment alloc]
            initWithFileHandleForReading:NSFileHandle.fileHandleWithStandardInput
                    fileHandleForWriting:NSFileHandle.fileHandleWithStandardOutput];
        config.serialPorts = @[tty];
        VZVirtioNetworkDeviceConfiguration *net = [[VZVirtioNetworkDeviceConfiguration alloc] init];
        net.attachment = [[VZFileHandleNetworkDeviceAttachment alloc]
            initWithFileHandle:[[NSFileHandle alloc] initWithFileDescriptor:atoi(argv[3]) closeOnDealloc:YES]];
        net.MACAddress = [[VZMACAddress alloc] initWithString:@(argv[4])];
        config.networkDevices = @[net];

        NSError *error = nil;
        if (![config validateWithError:&error]) {
            NSLog(@"Invalid guest configuration: %@", error);
            return 1;
        }
        vm = [[VZVirtualMachine alloc] initWithConfiguration:config];
        watch = [Watch new];
        vm.delegate = watch;
        [vm startWithCompletionHandler:^(NSError *err) {
            if (err) { NSLog(@"Guest start failed: %@", err); exit(1); }
            fprintf(stderr, "GUEST-STARTED\n");
        }];
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 140 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
            fprintf(stderr, "GUEST-TIMEOUT\n"); exit(124);
        });
        dispatch_main();
    }
}
