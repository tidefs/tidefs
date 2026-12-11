(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

Section Publication.
Context {key payload checksum generation : Type}.
Variable digest : payload -> checksum.
Variable find : key -> option (payload * generation * checksum).

(* The Pool builds the table from the exact submitted payload and only
   accepts a repeated key whose bytes equal the first occurrence. *)
Definition observation (entry : key * payload) :=
  match find (fst entry) with
  | Some (_, id, sum) => Some (id, sum)
  | None => None
  end.
Definition original (entry : key * payload) :=
  match find (fst entry) with
  | Some (_, id, _) => Some (id, digest (snd entry))
  | None => None
  end.
Definition exact (entry : key * payload) : Prop :=
  forall p id sum, find (fst entry) = Some (p, id, sum) ->
    p = snd entry /\ sum = digest p.

Theorem same_leaf_value_for_ordered_manifest inputs :
  Forall exact inputs -> map observation inputs = map original inputs.
Proof.
  intro H. induction H as [|x xs Hx Hxs IH]; [reflexivity|].
  simpl. rewrite IH. unfold observation, original.
  destruct (find (fst x)) as [[[p id] sum]|] eqn:E; [|reflexivity].
  destruct (Hx p id sum E) as [-> ->]. reflexivity.
Qed.

Theorem repeated_key_does_not_name_different_bytes k a b p id sum :
  exact (k, a) -> exact (k, b) -> find k = Some (p, id, sum) -> a = b.
Proof.
  intros A B H. destruct (A p id sum H) as [E _].
  destruct (B p id sum H) as [F _]. simpl in E, F. now rewrite <- E, <- F.
Qed.
End Publication.
Print Assumptions same_leaf_value_for_ordered_manifest.
Print Assumptions repeated_key_does_not_name_different_bytes.
