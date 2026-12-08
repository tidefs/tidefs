(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* Pinned generic/023..025: distinct names in existing, unrelated parent
   directories, no inode aliases, and no competing actor. For this shape,
   same-parent and cross-parent operations have the same two-name contract. *)
Inductive kind := Regular | Symlink | EmptyDir | Tree.
Inductive mode := Replace | NoReplace | Exchange.
Inductive refusal := Missing | Exists | IsDir | NotDir | NotEmpty.
Definition binding := option (kind * nat).
Definition names := (binding * binding)%type.

Definition may_replace (src dst : kind) : option refusal :=
  match src, dst with
  | (EmptyDir | Tree), (Regular | Symlink) => Some NotDir
  | (Regular | Symlink), (EmptyDir | Tree) => Some IsDir
  | (EmptyDir | Tree), Tree => Some NotEmpty
  | _, _ => None
  end.

Definition reject flags (before : names) : option refusal :=
  match before with
  | (None, _) => Some Missing
  | (Some _, None) => match flags with Exchange => Some Missing | _ => None end
  | (Some (src, _), Some (dst, _)) => match flags with
      | NoReplace => Some Exists | Exchange => None | Replace => may_replace src dst end
  end.

Definition step flags (before : names) : option refusal * names :=
  match reject flags before with
  | Some why => (Some why, before)
  | None => let '(src, dst) := before in
      (None, match flags with Exchange => (dst, src) | _ => (None, src) end)
  end.

Theorem refusal_unchanged flags before why after :
  step flags before = (Some why, after) -> after = before.
Proof. unfold step; destruct (reject flags before), before; congruence. Qed.

Theorem move_retains_source flags before after : flags <> Exchange ->
  step flags before = (None, after) -> after = (None, fst before).
Proof. intros M; unfold step; destruct (reject flags before), before, flags; cbn; congruence. Qed.

Theorem noreplace_existing src dst :
  step NoReplace (Some src, Some dst) = (Some Exists, (Some src, Some dst)).
Proof. now destruct src, dst. Qed.

Theorem exchange_exact src dst :
  step Exchange (Some src, Some dst) = (None, (Some dst, Some src)).
Proof. now destruct src, dst. Qed.

Corollary exchange_is_involution src dst :
  step Exchange (snd (step Exchange (Some src, Some dst))) = (None, (Some src, Some dst)).
Proof. rewrite exchange_exact; cbn [snd]; apply exchange_exact. Qed.

Definition kinds := [None; Some Regular; Some Symlink; Some EmptyDir; Some Tree].
Definition bind (number : nat) (k : option kind) := option_map (fun t => (t, number)) k.
Definition fixtures := flat_map (fun src => map (fun dst => (bind 1 src, bind 2 dst)) kinds) kinds.
Definition schedule := flat_map (fun cross => map (fun pair => (cross, pair)) fixtures) [false; true].
Lemma cases_per_flag : length schedule = 50.
Proof. reflexivity. Qed.
