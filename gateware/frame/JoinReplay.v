(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One live verifier slot. The record argument comes from the file adapter;
   expected command fields are packed independently before the write. *)
From Koika Require Import TypedSemantics.
Require Import FrameReplay FrameVerify VerifyReplay.
Import ListNotations.
Local Open Scope N_scope.
Definition join_input base mode ticket binding rx record abort := pack
  [(1083,base);(1,mode);(64,ticket);(64,binding);(1,rx);(512,record);(1,abort)].
Definition joined_output t ticket code hash stable := pack
  [(390,offered 1 t code hash);(1,stable);(64,ticket)].
Definition active (s:state) := negb (idle s) && negb (Bits.single s.[Refused]) && negb (Bits.single s.[Aborted]).
Definition rx_clock s word rec := clock s word (join_input (noise 0 1 32) 0 0 0 1 rec 0).
Definition keep_waiting s rec :=
  let after := rx_clock s (not_valid 0) rec in
  Nat.eqb (phase after) 4 && negb (Bits.single after.[ReceiptSeen]).
Definition result_is s word :=
  let held := clock s word (noise 57 6 32) in
  (* A bad offered word forces reset in the monitor: it cannot pass a hold. *)
  negb (idle held) && idle (clock held word (noise 0 1 0)).
(* A take competes with a start, beat, abort and a real receipt. The next
   idle offer must permit a separate start; a bad offer forces monitor reset
   and cannot pass this last check. No receipt crosses into the new command. *)
Definition take_then_reuse s word m t ticket binding record :=
  let next t ctl := join_input (sample 123 ctl 32 (manifest_word m) t) 1 ticket binding 1 record 1 in
  let held := clock s word (next (N.lxor t 1) 6) in
  (* On a take-cycle mismatch, withhold take and reset: a monitor reset
     would otherwise look just like successful retirement. *)
  let taken := clock_else held word (next (N.lxor t 1) 7) 0 in
  let again := clock taken (not_valid 4) (next (N.lxor t 2) 4) in
  negb (idle held) && idle taken && negb (Bits.single taken.[ReceiptSeen]) && active again &&
  negb (Bits.single again.[ReceiptSeen]).
Definition abort_input t := join_input (sample 0 1 32 0 t) 0 0 0 0 0 1.
(* The first data word carries the file receipt. No idle ticks separate
   block halves on this path; the late-receipt path keeps the stalled driver. *)
Definition joined_stream slot record words := match words with
  | [] => None
  | w::ws => let first := join_input (sample w 6 32 77 17) 0 0 0 1 record 0 in
    drive_with send_beat 77 800 (clock slot (not_valid 2) first) ws end.
(* The input pipeline must ignore both poisoned buses, but the receipt
   latch must still listen while the sender is not presenting a word. *)
Definition paused_transfer slot words m t ticket binding record := match words with
  | [] => false
  | w::ws => let pause data ctl len rx := join_input (sample data ctl len 0 17) 0 0 0 rx record 0 in
    let before := clock slot (not_valid 2) (pause 41 21 1 0) in
    let half := send_beat 77 before w false 32 in
    let receipt := clock half (not_valid 2) (pause 73 21 1 1) in
    let again := clock receipt (not_valid 2) (pause 37 4 0 0) in
    match drive_with send_beat 77 800 again ws with
    | Some out => take_then_reuse out (joined_output t ticket 0 (digest m) 1) m t ticket binding record
    | None => false end end.
(* Identical frame bytes on successive writes: only the captured identity
   and binding distinguish their receipts. Do not start from a fresh slot. *)
Definition next_write first first_word m words old_tag old_ticket old_binding old_record t ticket binding record :=
  let taken := clock_else first first_word (join_input (noise 0 1 32) 0 0 0 0 0 0) 0 in
  let cmd := join_input (sample 0 4 0 (manifest_word m) t) 1 ticket binding 1 old_record 0 in
  let slot := clock taken (not_valid 4) cmd in
  let stale := clock slot (not_valid 2) (join_input (sample 0 5 0 0 old_tag) 1 old_ticket old_binding 1 old_record 0) in
  idle taken && negb (Bits.single stale.[ReceiptSeen]) &&
  match drive_with send_beat 77 800 stale words with
  | Some pending => Nat.eqb (phase pending) 4 && keep_waiting pending old_record &&
    take_then_reuse (rx_clock pending (not_valid 0) record) (joined_output t ticket 0 (digest m) 1) m t ticket binding record
  | None => false end.
Definition histories m words t ticket binding record t2 ticket2 binding2 foreign damaged_hash :=
  let cmd := sample 0 4 0 (manifest_word m) t in
  let valid := join_input cmd 1 ticket binding 1 record 0 in
  let slot := clock fresh (not_valid 4) valid in (* coincident receipt must not count *)
  let early := rx_clock slot (not_valid 2) record in
  let success := joined_output t ticket 0 (digest m) 1 in
  let abort_word := joined_output t ticket 7 (digest m) 0 in
  let invalid_word := joined_output t 0 6 0 0 in
  let invalid := clock fresh (not_valid 4) (join_input cmd 1 0 binding 1 record 0) in
  let short := host_beat early 0 true 32 in
  result_is invalid invalid_word && result_is short (joined_output t ticket 1 0 0) &&
  negb (Bits.single slot.[ReceiptSeen]) && Bits.single early.[ReceiptSeen] &&
  result_is (clock early (not_valid 2) (abort_input t)) (joined_output t ticket 7 0 0) &&
  let damaged := firstn 2 words ++ map (fun w => N.lxor w 1) (firstn 1 (skipn 2 words)) ++ skipn 3 words in
  match joined_stream slot record words, drive 77 800 slot words, drive 77 800 early damaged with
  | Some early_result, Some waiting, Some mismatch =>
    (* A foreign receipt races with take, start and new input while the
       digest is ready but the result is not. Continue from that same slot. *)
    let still_waiting := clock waiting (not_valid 0)
      (join_input (sample 123 7 32 0 17) 0 0 0 1 foreign 0) in
    (* A matching record without receipt-valid must not offer a result.
       Probe the full invalid word again before asserting receipt-valid. *)
    let late_bus valid := join_input (sample 123 7 1 77 (N.lxor t 1)) 0 0 0 valid record 1 in
    let foreign_abort := clock still_waiting (not_valid 0) (late_bus 0) in
    let aborted := clock foreign_abort (not_valid 0) (abort_input t) in
    let after_abort := rx_clock aborted abort_word record in
    let stopped := clock waiting (not_valid 0) (join_input (noise 0 15 32) 0 0 0 1 record 1) in
    let next := clock stopped (not_valid 4)
      (join_input (sample 0 4 0 (manifest_word m) (N.lxor t 1)) 1 ticket binding 0 0 0) in
    (* Tag, ticket, binding or digest mismatch: not even one bit is ignored. *)
    result_is mismatch (joined_output t ticket 5 damaged_hash 0) &&
    take_then_reuse early_result success m t ticket binding record &&
    paused_transfer slot words m t ticket binding record &&
    next_write early_result success m words t ticket binding record t2 ticket2 binding2 foreign &&
    Nat.eqb (phase still_waiting) 4 && negb (Bits.single still_waiting.[ReceiptSeen]) &&
    forallb (fun pos => keep_waiting waiting (N.lxor record (N.shiftl 1 pos)))
      [0;64;128;192;256;511] &&
    take_then_reuse (clock foreign_abort (not_valid 0) (late_bus 1)) success m t ticket binding record &&
    idle after_abort && result_is aborted abort_word && idle stopped &&
    let late := rx_clock next (not_valid 2) record in active late && negb (Bits.single late.[ReceiptSeen])
  | _, _, _ => false end.
