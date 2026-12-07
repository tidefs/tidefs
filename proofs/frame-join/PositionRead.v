(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool NArith.NArith Lists.List.
Import ListNotations.
Local Open Scope N_scope.

Inductive bank := Command | Receipt | Produced | Credited | Decided.
Inductive half := Low | High.
Definition banks := [Command;Receipt;Produced;Credited;Decided].
Definition base b := match b with Command=>0x058 | Receipt=>0x098 | Produced=>0x0d0
                                    | Credited=>0x0d8 | Decided=>0x10c end.
Definition offset b h := base b + match h with Low=>0 | High=>4 end.
Definition words := flat_map (fun b=>[(b,Low);(b,High)]) banks.
Definition addr (w:bank*half) := offset (fst w) (snd w).
Definition decode a := find (fun w=>N.eqb a (addr w)) words.
Theorem host_word : forall b h, decode (offset b h)=Some (b,h).
Proof. destruct b,h; reflexivity. Qed.
Theorem no_alias : forall a w, decode a=Some w <-> a=addr w.
Proof. intros a [b h]; split; intro H.
  apply find_some in H as [_ H]; now apply N.eqb_eq in H.
  subst a; apply host_word. Qed.

(* Parametric guard: the RTL and the executable evaluator use the same
   conjunction, comparisons and explicit lifecycle allowlist. *)
Section Guard.
Context {B W:Type} (both either:B->B->B) (inv:B->B) (eq:W->W->B).
Definition guard zero open_ draining reset arm close release rd wr state owner caller :=
  both (both rd (inv wr))
  (both (inv (either (either reset arm) (either close release)))
  (both (either (eq state open_) (eq state draining))
        (both (inv (eq owner zero)) (eq owner caller)))).
End Guard.
Record pins := P { reset:bool; arm:bool; close:bool; release:bool; rd:bool; wr:bool;
                   state:N; owner:N; caller:N }.
Definition allowed p := guard andb orb negb N.eqb 0 1 2 (reset p) (arm p) (close p)
  (release p) (rd p) (wr p) (state p) (owner p) (caller p).
Definition exclusive p := rd p=true /\ wr p=false /\ reset p=false /\ arm p=false /\
  close p=false /\ release p=false /\ (state p=1 \/ state p=2) /\ owner p<>0 /\ owner p=caller p.
Lemma gate_exact : forall p, allowed p=true <-> exclusive p.
Proof. intros p. unfold allowed,guard,exclusive. rewrite !andb_true_iff, !negb_true_iff,
  !orb_false_iff, orb_true_iff, !N.eqb_eq, N.eqb_neq. tauto. Qed.
Definition slice h (n:N) := match h with Low=>n mod 2^32 | High=>n / 2^32 end.
Definition read_word p a (position:bank->N) := if allowed p then
  match decode a with Some (b,h)=>(true,slice h (position b)) | None=>(false,0) end
  else (false,0).
Theorem read_exact : forall p a pos data,
  read_word p a pos=(true,data) <-> exclusive p /\
    exists b h, a=offset b h /\ data=slice h (pos b).
Proof. intros p a pos data; split.
  - unfold read_word. destruct (allowed p) eqn:G; [|discriminate].
    destruct (decode a) as [[b h]|] eqn:E; [|discriminate]. intro H; inversion H; subst.
    split; [now apply gate_exact|]. exists b,h; split; [now apply no_alias in E|reflexivity].
  - intros [G [b [h [-> ->]]]]. apply gate_exact in G. unfold read_word; now rewrite G,host_word.
Qed.
Theorem refusal_zero : forall p a pos,
  (~exclusive p \/ (forall b h, a<>offset b h)) -> read_word p a pos=(false,0).
Proof. intros p a pos H. unfold read_word. destruct (allowed p) eqn:G; auto.
  destruct (decode a) as [[b h]|] eqn:E; auto. apply gate_exact in G. apply no_alias in E.
  destruct H as [H|H]; [contradiction|exfalso; exact (H b h E)]. Qed.
