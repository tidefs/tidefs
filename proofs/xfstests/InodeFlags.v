(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.

(* generic/079 subset: one regular file, a caller authorized to change
   flags where the interface exists, and no competing actor. Data guards
   are separate from admitting flag ioctls. No directory/ACL model here. *)
Inductive flag := Ordinary | Immutable | AppendOnly.
Inductive op := Get | SetProtection (requested : flag) | Overwrite (bytes : list nat)
             | Append (bytes : list nat) | Truncate | Unlink.
Inductive result := Applied | Observed (actual : flag) | Unsupported | Denied.
Record file := File { protection : flag; bytes : list nat; linked : bool }.

Definition step supports f op :=
  match op with
  | Get => if supports : bool then (Observed (protection f), f) else (Unsupported, f)
  | SetProtection flag => if supports : bool then (Applied, File flag (bytes f) (linked f)) else (Unsupported, f)
  | Overwrite b => match protection f with Ordinary => (Applied, File Ordinary b (linked f))
                   | _ => (Denied, f) end
  | Append b => match protection f with Immutable => (Denied, f)
                | flag => (Applied, File flag (bytes f ++ b) (linked f)) end
  | Truncate => match protection f with Ordinary => (Applied, File Ordinary [] (linked f))
                | _ => (Denied, f) end
  | Unlink => match protection f with Ordinary => (Applied, File Ordinary (bytes f) false)
              | _ => (Denied, f) end
  end.

Theorem no_ioctl_is_not_protection f flag :
  step false f Get = (Unsupported, f) /\ step false f (SetProtection flag) = (Unsupported, f).
Proof. auto. Qed.

Theorem refusal_unchanged supports f op r f' :
  step supports f op = (r, f') -> (r = Unsupported \/ r = Denied) -> f' = f.
Proof. destruct op, supports; cbn [step] in *; try destruct (protection f); intros H [U|D]; congruence. Qed.

Theorem immutable_data_unchanged supports f op :
  protection f = Immutable -> (forall flag, op <> SetProtection flag) ->
  snd (step supports f op) = f.
Proof. intros S NotSet. destruct op; cbn [step]; try rewrite S; try reflexivity.
  - now destruct supports.
  - exfalso. now apply (NotSet requested). Qed.

Theorem append_only_preserves_prefix supports f op :
  protection f = AppendOnly -> (forall flag, op <> SetProtection flag) ->
  exists suffix, bytes (snd (step supports f op)) = bytes f ++ suffix.
Proof.
  intros S NotSet. destruct op; simpl; try rewrite S.
  - destruct supports; exists []; now rewrite app_nil_r.
  - exfalso. now apply (NotSet requested).
  - exists []; now rewrite app_nil_r.
  - exists bytes0. reflexivity.
  - exists []; now rewrite app_nil_r.
  - exists []; now rewrite app_nil_r.
Qed.
