(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Testbench only. The finite-width gates are in FrameCheck. *)
From Koika Require Import CircuitSemantics.
Require Import FrameCheck.
Import ListNotations.
Record manifest := Ref { kind_id:N; length_bytes:N; object_id:N; version_id:N;
  ordinal_id:N; dataset_id:N; digest:N }.
Definition drive (m:manifest) (size hash:N) (done:bool) (index:nat) (beat:N)
    (header_bad pad_bad:bool) : pins := ContextEnv.(create) (V:=fun p => bits (width p))
  (fun p => Bits.of_N (width p) (match p with
    | Index => N.of_nat index | Beat => beat | Received => size
    | Kind => kind_id m | Length => length_bytes m | Object => object_id m
    | Version => version_id m | Ordinal => ordinal_id m | Dataset => dataset_id m
    | SeenHeaderError => if header_bad then 1 else 0
    | SeenPaddingError => if pad_bad then 1 else 0
    | ExpectedHash => digest m | ActualHash => hash | HashDone => if done then 1 else 0 end)%N).
Fixpoint consume (m:manifest) (index:nat) (beats:list N) (h p:bool) :=
  match beats with
  | [] => (h,p)
  | word::tail => let r := drive m 0 0 false index word h p in
    consume m (S index) tail (high r header_error) (high r padding_error)
  end.
Definition replay (m:manifest) (size hash:N) (done:bool) (beats:list N) : nat :=
  let '(h,p) := consume m 0 beats false false in
  Bits.to_nat (eval (drive m size hash done 0 0 h p) verdict).
