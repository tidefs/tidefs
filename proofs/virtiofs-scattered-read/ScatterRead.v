(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia Strings.String.
Import ListNotations.
Local Open Scope nat_scope.
Definition chunk (room left:nat) := Nat.min room left.
Fixpoint pieces {A} (caps:list nat) (data:list A) : list (list A) :=
 match caps with []=>[] | c::cs=>firstn c data::pieces cs (skipn c data) end.
Fixpoint capacity caps := match caps with []=>0 | c::cs=>c+capacity cs end.
Theorem ordered_complete {A} caps (data:list A) : List.length data<=capacity caps ->
 List.concat (pieces caps data)=data.
Proof. revert data;induction caps as [|c cs IH];intros data H.
 - destruct data;cbn in *;congruence || lia.
 - cbn [pieces List.concat]. rewrite IH;[apply firstn_skipn|]. rewrite length_skipn. cbn in H;lia. Qed.
Theorem piece_length {A} c (data:list A) : List.length(firstn c data)=chunk c (List.length data).
Proof. apply length_firstn. Qed.
Definition fill {A} (old data:list A) := List.app (firstn (List.length old) data) (skipn (chunk (List.length old) (List.length data)) old).
Theorem unused_suffix {A} (old data:list A) : let k:=chunk (List.length old) (List.length data) in skipn k (fill old data)=skipn k old.
Proof. cbn zeta;unfold fill; rewrite skipn_app,piece_length,Nat.sub_diag,skipn_all2;[reflexivity|rewrite piece_length;lia]. Qed.
(* Bounds and previous-area checks precede any store. address_ok is the
   lower mapping/range checker, not a proof of physical isolation. *)
Definition allowed count total len := (count <? 32) && (0 <? len) && (total+len <=? 131072).
Fixpoint preflight count total (xs:list (nat*bool)) : option nat := match xs with
 | []=>Some total | (len,address_ok)::t=>if address_ok && allowed count total len then preflight (S count) (total+len) t else None end.
Theorem checked_all xs c t n : preflight c t xs=Some n ->
 Forall (fun seg=>snd seg=true /\ 0<fst seg) xs /\ n=t+capacity (List.map fst xs).
Proof. revert c t;induction xs as [|[l b] xs IH];intros c t H;cbn in *. inversion H;subst;split;[constructor|lia].
 destruct (b && allowed c t l) eqn:E;try discriminate;apply andb_true_iff in E as [B A]. unfold allowed in A;apply andb_true_iff in A as [A _];apply andb_true_iff in A as [_ L];apply Nat.ltb_lt in L.
 specialize (IH _ _ H) as [F S];split;[constructor;auto|lia]. Qed.
Theorem bounds xs c t n : c<=32 -> t<=131072 -> preflight c t xs=Some n -> c+List.length xs<=32 /\ n<=131072.
Proof. revert c t;induction xs as [|[l b] xs IH];intros c t C T H;cbn [preflight] in H. injection H as E;subst n. split;[rewrite Nat.add_0_r;exact C|exact T].
 destruct (b && allowed c t l) eqn:E;try discriminate;apply andb_true_iff in E as [_ A];unfold allowed in A;apply andb_true_iff in A as [A M];apply andb_true_iff in A as [K _];apply Nat.ltb_lt in K;apply Nat.leb_le in M. specialize(IH (S c) (t+l) ltac:(lia) M H) as [K2 B2];split;[cbn [List.length];lia|exact B2]. Qed.
Theorem invalid_tail_never_passes before after c total len :
 preflight c total (List.app before ((len,false)::after))=None.
Proof. revert c total; induction before as [|[l valid] before IH];intros;cbn [List.app preflight];auto.
 destruct (valid && allowed c total l);auto. Qed.
Inductive op := Count | Positive | Budget.
Definition guards := [Count;Positive;Budget].
Definition eval c t l g := match g with Count=>c <? 32|Positive=>0 <? l|Budget=>t+l <=? 131072 end.
Theorem guards_exact c t l : forallb (eval c t l) guards=allowed c t l.
Proof. unfold allowed;cbn [guards forallb eval];destruct (c <? 32),(0 <? l),(t+l <=? 131072);reflexivity. Qed.
Open Scope string_scope.
Definition render g := match g with Count=>"count < MAX_DATA_SEGMENTS as usize"|Positive=>"len > 0"|Budget=>"total.saturating_add(len) <= MAX_DATA_BYTES as usize" end.
Set Printing Width 1000.
Redirect "scatter-admit" Eval vm_compute in String.concat " && " (List.map render guards).
Inductive term := Room | Left | Min (a b:term).
Definition step_width := Min Room Left.
Fixpoint value room left e := match e with Room=>room|Left=>left|Min a b=>Nat.min (value room left a) (value room left b) end.
Theorem width_exact room left : value room left step_width=chunk room left. Proof. reflexivity. Qed.
Fixpoint code e := match e with Room=>"range.len()"|Left=>"bytes.len()"|Min a b=>code a++".min("++code b++")" end.
Redirect "scatter-take" Eval vm_compute in code step_width.
