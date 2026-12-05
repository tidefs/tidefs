(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Bool.Bool Lia.
Require Import EditPreflight EditReuse.
Import ListNotations.

(* File transactions run on an already published filesystem: lifecycle is
   reused. The two root labels are updated in place, not in append slots. *)
Inductive frame := Data (i:nat) | ChunkMap | Names | Inodes | Manifest | Catalog | Allocator.
Definition metadata create := (if create:bool then [Names] else []) ++ [Inodes;Manifest;Catalog;Allocator].
Definition maybe_map indirect := if indirect:bool then [ChunkMap] else [].
Definition bit (b:bool) := if b then 1 else 0.
Definition sum_with {T} (add:T->T->T) data index meta := add (add data index) meta.
Definition charge changes indirect create := sum_with Nat.add changes (bit indirect) (length (metadata create)).

(* Independently enumerate successful appends; retained data and holes cost
   no data slot. Preflight returns the ordinal list used in the reservation. *)
Fixpoint data_writes (next:nat->option staging) is_ := match is_ with []=>[] | i::rest=>
  match next i with Some Build=>Data i :: data_writes next rest | _=>data_writes next rest end end.
Definition writes next is_ indirect create := data_writes next is_ ++ maybe_map indirect ++ metadata create.
Theorem prepared_appends next is_ : data_writes next is_=map Data (pending next is_).
Proof. induction is_ as [|i rest IH]; [reflexivity|]. unfold pending in *; cbn [data_writes filter];
  destruct (next i) as [[]|]; cbn; congruence. Qed.
Theorem reservation_exact next is_ ind create : charge (length (pending next is_)) ind create = length (writes next is_ ind create).
Proof. unfold charge,sum_with,writes; rewrite prepared_appends,!length_app,length_map. destruct ind; cbn [maybe_map bit length]; lia. Qed.
Fixpoint spend (slots:nat) (todo:list frame) := match todo with []=>Some slots | _::rest=>
  match slots with 0=>None | S n=>spend n rest end end.
Lemma spend_exact slots todo : spend slots todo = if length todo <=? slots then Some (slots-length todo) else None.
Proof. revert slots; induction todo as [|f rest IH]; intros [|slots]; cbn [spend length Nat.leb Nat.sub]; try reflexivity; apply IH. Qed.
Theorem admitted_suffix slots next is_ ind create pre rest : writes next is_ ind create=pre++rest ->
  charge (length (pending next is_)) ind create <= slots -> spend slots pre = Some (slots-length pre) /\ length rest<=slots-length pre.
Proof. intros E. rewrite reservation_exact,E,length_app,spend_exact. destruct (Nat.leb_spec (length pre) slots); intuition lia. Qed.
Definition fits_with {N P} (both:P->P->P) (le:N->N->P) (sub div:N->N->N) cur lim block need :=
  both (le cur lim) (le need (div (sub lim cur) block)).
Definition fits := fits_with andb Nat.leb Nat.sub Nat.div.
Theorem byte_budget_exact cur lim block need : 0<block -> fits cur lim block need=true <-> cur + need*block<=lim.
Proof. intro Pos; unfold fits,fits_with; rewrite andb_true_iff,!Nat.leb_le.
  pose proof (Nat.div_mod (lim-cur) block ltac:(lia)); pose proof (Nat.mod_upper_bound (lim-cur) block ltac:(lia)); nia. Qed.
Definition attempt slots next is_ ind create := if charge (length (pending next is_)) ind create <=? slots
  then writes next is_ ind create else [].
Corollary one_short_no_append next is_ ind create : let cost:=length (writes next is_ ind create) in
  attempt (cost-1) next is_ ind create=[] /\ spend cost (attempt cost next is_ ind create)=Some 0.
Proof. unfold attempt. rewrite reservation_exact. cbv zeta. set (cost:=length _).
  assert (P:0<cost) by (unfold cost,writes,metadata; rewrite !length_app; cbn; lia).
  destruct (Nat.leb_spec cost (cost-1)); [lia|]. rewrite Nat.leb_refl,spend_exact; fold cost; rewrite Nat.leb_refl,Nat.sub_diag; auto. Qed.
(* Staging visits old slots past new EOF to detect discarded corruption. Those
   checks must not inflate the number of new frames reserved. *)
Lemma outside_free next n start : (forall i, start<=i -> next i=None) -> pending next (seq start n)=[].
Proof. revert start; induction n as [|n IH]; intros start H; [reflexivity|]. unfold pending; cbn [seq filter];
  rewrite H by lia. cbn [builds]. apply IH. intros; apply H; lia. Qed.
Theorem old_tail_free next old new : (forall i, new<=i -> next i=None) ->
 pending next (seq 0 (Nat.max old new))=pending next (seq 0 new).
Proof. intro H. replace (Nat.max old new) with (new + (Nat.max old new-new)) by lia.
 rewrite seq_app. unfold pending. rewrite filter_app. fold (pending next (seq (0+new) (Nat.max old new-new))).
 rewrite outside_free by exact H. apply app_nil_r. Qed.
