(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Testbench. All engine transitions are the actual typed, scheduled rule. *)
From Koika Require Import TypedSemantics.
Require Import FrameReplay FrameHash.
Import ListNotations.
Definition state := ContextEnv.(env_t) R.
Definition power_up : state := ContextEnv.(create) initial.
Definition phase (s:state) := Bits.to_nat s.[Phase].
Definition value (s:state) := Bits.to_N s.[CV].
Definition expected_port s := match phase s with
  | 0 => N.shiftl 4 256 | 1 | 2 => N.shiftl 2 256
  | 4 => N.lor (N.shiftl 1 256) (value s) | _ => 0%N end.
Definition clock (s:state) (ctrl data:N) :=
  let sigma (p:port) : Sig_denote (Sigma p) := fun offered =>
    Bits.of_N 260 (if N.eqb (Bits.to_N offered) (expected_port s)
      then N.lor (N.shiftl ctrl 256) data else N.shiftl 8 256) in
  interp_cycle sigma rules schedule s.

(* ctrl bits above the input word: ready-to-take-result, valid-beat, start,
   reset. The host can stall at any beat. Drive stray start/data in busy
   cycles and continue to hold the result without acknowledging it. *)
Fixpoint stream fuel (s:state) (words:list N) (pause:bool) : option state :=
  match fuel with
  | O => None
  | S k => match phase s with
    | 1 | 2 => match words with
      | [] => None
      | w::ws => if pause then stream k (clock s 0 42) words false
                 else stream k (clock s 2 w) ws true end
    | 3 => stream k (clock s 6 42) words pause
    | 4 => match words with [] => Some s | _ => None end
    | _ => None end
  end.
Definition start (s:state) := clock s 4 0.
Definition verify_result (s:state) (m:manifest) (words:list N) (expected:N) (code:nat) :=
  match stream 800 (start s) words true with
  | None => false
  | Some held => let held' := clock held 6 42 in
    Nat.eqb (phase held') 4 && N.eqb (value held) expected && N.eqb (value held') expected &&
    Nat.eqb (replay m 4096 (value held') true words) code &&
    Nat.eqb (phase (clock held' 1 0)) 0 && Nat.eqb (phase (clock held' 15 0)) 0
  end.

(* Stop one beat short with dirty chunk and subtree registers. Stalling cannot
   finish the frame. Reset just before the root's final round wins over a
   concurrent start, valid beat and result acknowledgment. *)
Fixpoint prefix fuel (s:state) (words:nat) : option state :=
  match fuel with
  | O => None
  | S k => match phase s, words with
    | 1, S n | 2, S n => prefix k (clock s 2 99) n
    | 1, O | 2, O => Some s
    | 3, _ => prefix k (clock s 0 0) words
    | _, _ => None end end.
Definition reset_then_hash m words expected code :=
  match prefix 700 (start power_up) 127 with
  | None => false
  | Some partial =>
    let stalled := Nat.iter 32 (fun s => clock s 0 0) partial in
    let almost := Nat.iter 20 (fun s => clock s 0 0) (clock stalled 2 99) in
    let idle := clock almost 15 99 in
    let quiet := Nat.iter 32 (fun s => clock s 3 99) idle in
    Nat.eqb (phase stalled) 2 && Nat.eqb (phase (clock stalled 15 0)) 0 &&
    Nat.eqb (phase almost) 3 && Nat.eqb (Bits.to_nat almost.[Node]) 2 &&
    Nat.eqb (Bits.to_nat almost.[RoundNo]) 6 && Nat.eqb (phase idle) 0 &&
    Nat.eqb (phase quiet) 0 && verify_result quiet m words expected code
  end.
