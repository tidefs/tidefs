(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Mount_control

let () =
  assert (classify_lookup NameTooLong = UncachedError NameTooLong);
  assert (classify_lookup Missing = Negative);
  assert (classify_lookup Io = UncachedError Io && classify_lookup Other = UncachedError Io);
  assert (classify_lookup Access = UncachedError Access && classify_lookup NotDirectory = UncachedError NotDirectory);
  let volume = Serving (17, [2; 4; 6]) in
  let refusals = [Attach (17, [2; 4; 6]), MissingTarget, Detached;
                  Attach (17, []), UnboundLoop, Detached;
                  Attach (17, []), WrongFilesystem, Detached;
                  Detach, UnmountedDeviceAlias, volume;
                  Detach, OverlongComponent, volume;
                  Detach, LazyInteriorAlias, volume] in
  List.iter (fun (op, target, state) -> assert (mount_control op target state = (Refused, state))) refusals;
  assert (mount_control Detach Ready volume = (Complete, Detached));
  assert (observe true Running (cycles 10) = (List.init 20 (fun _ -> Ack), Running));
  let refusals = List.init 20 (fun i -> if i mod 2 = 0 then Unsupported else Invalid) in
  assert (observe false Running (cycles 10) = (refusals, Running));
  print_endline "generic/067 and generic/068: mount refusals, lookup errors, and freeze transitions match"
