(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Port-level tests: one live rule. Only the testbench sees the Rust oracle;
   comparison failure on the offered port forces reset, not a forged result. *)
From Koika Require Import TypedSemantics.
Require Import FrameReplay FrameVerify.
Import ListNotations.
Local Open Scope N_scope.
Definition state := ContextEnv.(env_t) R.
Definition fresh : state := ContextEnv.(create) initial.
Definition pack (fields:list (N * N)) :=
  fold_right (fun '(w,v) hi => N.lor v (N.shiftl hi w)) 0 fields.
Definition manifest_word (m:FrameReplay.manifest) := pack [(16,kind_id m);(32,length_bytes m);
  (128,object_id m);(64,version_id m);(64,ordinal_id m);(128,dataset_id m);(256,digest m)].
Definition tag : N := 0xa57e00000000003380000000000000a1.
Definition sample data control length m t :=
  pack [(256,data);(5,control);(6,length);(688,m);(128,t)].
Definition noise data control length := sample data control length 77 17.
Definition offered signals result_tag code hash :=
  pack [(256,hash);(3,code);(128,result_tag);(3,signals)].
Definition not_valid signals := offered signals 0 6 0.
Definition phase (s:state) := Bits.to_nat s.[Hash FrameHash.Phase].
Definition idle (s:state) := Nat.eqb (phase s) 0 && negb (Bits.single s.[BadSize] || Bits.single s.[Refused] || Bits.single s.[Aborted]).
Definition clock_else (s:state) (expect incoming unexpected:N) :=
  let sigma (p:port) : Sig_denote (Sigma p) := fun out =>
    Bits.of_N 1726 (if N.eqb (Bits.to_N out) expect then incoming else unexpected) in
  interp_cycle sigma rules schedule s.
Definition clock s expect incoming := clock_else s expect incoming (noise 0 8 0).
Definition open_frame s m := clock s (not_valid 4) (sample 57 7 32 (manifest_word m) tag).
Definition send_beat (live:N) (s:state) w (last:bool) len :=
  clock s (not_valid 2) (sample w (if last then 22 else 6) len live 17).
Definition host_beat_with (live:N) (s:state) w (last:bool) len :=
  (* Throw away an unasserted poisoned beat, including premature LAST;
     change tag and manifest while START is asserted during transfer. *)
  let stalled := clock s (not_valid 2) (noise 13 20 1) in
  send_beat live stalled w last len.
Definition host_beat := host_beat_with 77.
Fixpoint drive_with (beat:N -> state -> N -> bool -> N -> state) live fuel (s:state) (words:list N) : option state :=
  match fuel with
  | O => None
  | S k => match phase s with
    | 1%nat | 2%nat => match words with
      | [] => Some s
      | w::ws => let last := Nat.eqb (Bits.to_nat s.[Beats]) 127 in
        drive_with beat live k (beat live s w last 32) ws end
    | 3%nat => drive_with beat live k (clock s (not_valid 0) (sample 0 23 0 live 17)) words
    | 4%nat => match words with [] => Some s | _ => None end
    | _ => None end end.
Definition drive := drive_with host_beat_with.
Definition held (s:state) := Bits.single s.[BadSize] || Nat.eqb (phase s) 4.
Definition check_result s code hash :=
  let expected := offered 1 tag code hash in
  let blocked := clock s expected (noise 7 22 17) in
  held s && held blocked && idle (clock blocked expected (noise 17 7 31)).
Definition verified_from s m ws code hash :=
  (* Change the command wires to a reference for the actual bytes, even when
     the admitted digest was wrong. A late rebind must not repair it. *)
  let replacement := pack [(432, N.land (manifest_word m) (N.ones 432)); (256,hash)] in
  match drive replacement 800 (open_frame s m) ws with
  | None => false | Some result => check_result result code hash end.
Definition integrated m ws code hash := verified_from fresh m ws code hash.

(* Branch from beat 127 of an old request to exercise both exact end-of-frame
   signaling and cancellation. The reset is on the last compression tick. *)
Definition interrupted m ws code hash :=
  let s := open_frame fresh m in
  let size_err st := check_result st 1 0 in
  size_err (host_beat s 0 true 32) && size_err (host_beat s 0 false 0) &&
  match drive 77 700 s (repeat 99 127) with
  | None => false
  | Some partial =>
    let almost := Nat.iter 20 (fun st => clock st (not_valid 0) (noise 1 6 32))
                  (host_beat partial 99 true 32) in
    let stopped := clock almost (not_valid 0) (noise 17 15 32) in
    size_err (host_beat partial 99 false 32) && size_err (host_beat partial 99 true 31) &&
    Nat.eqb (phase almost) 3 && Nat.eqb (Bits.to_nat almost.[Hash FrameHash.RoundNo]) 6 &&
    Nat.eqb (Bits.to_nat almost.[Hash FrameHash.Node]) 2 && idle stopped &&
    verified_from stopped m ws code hash
  end.
