(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia Strings.String.
Import ListNotations.
Inductive check := Exact | Complete.
Definition checks := [Exact; Complete].
Definition guard (exact complete:bool) := forallb (fun c=>match c with Exact=>exact|Complete=>complete end) checks.
Definition publish {A} exact complete (decoded:A) :=
 if guard exact complete then Some decoded else None.
Theorem publish_only_verified {A} e c (decoded trusted view:A) :
 (e=true -> c=true -> decoded=trusted) -> publish e c decoded=Some view -> view=trusted.
Proof. intros H E; destruct e,c; cbn [publish guard checks forallb andb] in E; try discriminate. injection E as <-. exact (H eq_refl eq_refl). Qed.
(* Image, its open handles, and source namespace are separate. Read only
   registered memory; changing the source cannot retarget an acquired FD. *)
Section Image.
Variable A:Type.
Inductive state := Unloaded | Live (image:A) (opens:nat) (source:bool).
Inductive step : state -> state -> Prop :=
| pin a n s : step (Live a n s) (Live a (S n) s)
| close a n s : step (Live a (S n) s) (Live a n s)
| unlink a n s : step (Live a n s) (Live a n false)
| unload a s : step (Live a 0 s) Unloaded.
Theorem held_no_unload a n s : ~step (Live a (S n) s) Unloaded.
Proof. intro H;inversion H. Qed.
Theorem immutable a n s b m t : step (Live a n s) (Live b m t) -> a=b.
Proof. intro H;inversion H;reflexivity. Qed.
End Image.
(* Assumes sound BLAKE3 and canonical row checks, a trusted external ID,
   Linux module ownership and successful bounded allocation, not fsync. *)
Local Open Scope string_scope.
Definition rust_guard := concat " && " (map (fun c=>match c with Exact=>"exact"|Complete=>"complete" end) checks).
Set Printing Width 1000000.
Redirect "native_image_guard" Eval vm_compute in rust_guard.
