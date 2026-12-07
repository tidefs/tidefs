(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Run the actual extracted decision functions. Network order is chosen by this
   witness, not by either endpoint. Natural numbers here are small test inputs. *)
open Holder
let take what = function Some x -> x | None -> failwith what
let check what b = if not b then failwith what
let busy b = check "writer admitted too early" (acquire b 3 Write = None)
let () =
  let b, a = take "first reader" (acquire empty 1 Read) in
  let b, z = take "second reader" (acquire b 2 Read) in
  let x = offer initial a in
  let pin id x = take "read pin" (begin_use x a.serial Read id) in
  let x = x |> pin 1 |> pin 2 in
  check "read holder mutated" (begin_use x a.serial Write 3 = None);
  let b = start_recall (start_recall b 1 a.serial) 2 z.serial in
  (* Recall reaches holder 2 before its offer. Replay that offer twice. *)
  let y = recall initial z.serial in
  let y = offer (offer y z) z in
  check "late offer reopened" (begin_use y z.serial Read 1 = None);
  check "empty holder cannot return" (can_return y z.serial);
  let b = returned b 2 z.serial in
  busy b;
  busy (returned (returned b 2 a.serial) 1 z.serial);
  let x = recall x a.serial in
  check "recall admitted a new read" (begin_use x a.serial Read 3 = None);
  let x = end_use (end_use (end_use x z.serial 2) a.serial 1) a.serial 1 in
  check "duplicate/unrelated completion drained a live read" (not (can_return x a.serial));
  let x = end_use x a.serial 2 in
  check "drained holder cannot return" (can_return x a.serial);
  let b = returned b 1 a.serial in
  let b, w = take "successor writer" (acquire b 3 Write) in
  check "reader joined a writer" (acquire b 1 Read = None);
  let writer = offer initial w in
  let writer = take "delegated write" (begin_use writer w.serial Write 1) in
  let writer = take "writer reads own view" (begin_use writer w.serial Read 2) in
  let b = start_recall b 3 w.serial in
  let writer = end_use (recall writer w.serial) w.serial 2 in
  check "returned with unresolved write" (not (can_return writer w.serial));
  let writer = end_use writer w.serial 1 in
  check "drained writer cannot return" (can_return writer w.serial);
  let b = returned b 3 w.serial in
  let _, a2 = take "original reader reacquires" (acquire b 1 Read) in
  let x = recall (offer x a2) a.serial in
  check "late recall closed successor" (begin_use x a2.serial Read 1 <> None);
  check "old request borrowed successor grant" (begin_use x a.serial Read 4 = None);
  print_endline "Two readers -> writer -> reader; recall-before-offer, pending I/O and stale messages checked."
