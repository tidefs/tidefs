(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith.
Import ListNotations.
(* A deferred caller-supplied data address is not owned by this dispatcher.
   The model's byte ranges are offsets in a file, not user addresses. *)
Inductive operation := Read | Write | Flush | Discard | WriteZeroes.
Inductive request := Fsync | Punch (offset length:N) | Zero (offset length:N).
Definition classify op off len := match op with
| Read | Write => None | Flush => Some Fsync
| Discard => Some (Punch off len) | WriteZeroes => Some (Zero off len) end.
Definition borrows_buffer op := match op with Read | Write => true | _ => false end.
Theorem admitted_exact op off len : (exists r, classify op off len = Some r) <-> borrows_buffer op = false.
Proof. destruct op; cbn; split; try (intros [r H]; discriminate); try discriminate;
 intros; eauto. Qed.
Definition decode r := match r with Fsync=>(Flush,None) | Punch o n=>(Discard,Some (o,n)) | Zero o n=>(WriteZeroes,Some (o,n)) end.
Theorem operation_and_range op off len r : classify op off len=Some r ->
 decode r=(op,match op with Flush=>None | _=>Some (off,len) end).
Proof. destruct op; simpl; intros H; inversion H; reflexivity. Qed.
