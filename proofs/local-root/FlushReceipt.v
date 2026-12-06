(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith Bool Lia.
Require Import RootPublication.

(* The adapter fetches the last committed root ONLY after this particular
   flush succeeds. Backends without root reporting may successfully return None. *)
Inductive event (E:Type) := FetchRoot | Refuse (err:E).
Arguments FetchRoot {_}. Arguments Refuse {_} _.
Definition next {E} (failure:option E) := match failure with Some e=>Refuse e|None=>FetchRoot end.
Definition receipt {R E} (attempt : option E) (get : unit -> option R) : (option R + E)%type :=
  match next attempt with Refuse err=>inr err | FetchRoot=>inl (get tt) end.
Lemma failed_never_receipts R E (err:E) (get:unit -> option R) : receipt (Some err) get = inr err.
Proof. reflexivity. Qed.
Lemma success_uses_current R E (get:unit -> option R) : @receipt R E None get = inl (get tt).
Proof. reflexivity. Qed.

(* Descendants include arbitrary later crash cuts (not only successful
   writes), and repairs. This is a generation floor, not byte persistence. *)
Inductive later : disk -> nat -> disk -> nat -> Prop :=
| Here d f : later d f d f
| Write d f x g cut : later d f x g -> (highest x=0 \/ mirrored x (highest x)) ->
    later d f (publish x (S (highest x)) cut) (after_reply g (S (highest x)) cut)
| Repair d f x h g dest o : later d f x h ->
    x (Nat.odd g) (other dest)=Valid g -> x (Nat.odd g) dest<>Valid g ->
    later d f (repair x g dest o) h.
Lemma later_preserves d f x h : later d f x h -> reachable d f -> reachable x h /\ f<=h.
Proof. intros L R;induction L as [|d f x g t H IH Ready|d f x g k dest o H IH S D].
 - auto.
 - destruct (IH R) as [G FG];split;[now apply Rotate|]. destruct t;cbn;try assumption.
   destruct (durable_pair _ _ G) as [->|[w [Bound Mirrored]]];[lia|]. pose proof (mirror_le_highest _ _ Mirrored);lia.
 - destruct (IH R);split;[eapply Stabilize;eassumption|assumption]. Qed.
Theorem flushed_floor d f x h selected (reply:option nat) : reachable d f ->
 @receipt nat unit None (fun _=>Some f)=inl reply -> later d f x h ->
 select x=Some selected -> reply=Some f /\ f<=selected.
Proof. intros R E L S;inversion E;subst;destruct (later_preserves _ _ _ _ L R) as [X F];
 pose proof (no_acknowledged_rollback _ _ _ X S);split;[reflexivity|lia]. Qed.

(* A raw OS errno is positive; a failed ublk completion must be negative. *)
Local Open Scope Z_scope.
Definition maximum := 4095.
Definition minimum := 1. Definition fallback := 5.
Definition raw_error r := match r with Some n=>if (minimum<=?n) && (n<=?maximum) then -n else -fallback | None=> -fallback end.
Lemma raw_negative r : -maximum<=raw_error r<0.
Proof. destruct r;cbn [raw_error];[destruct (_ && _) eqn:T|];try (apply andb_true_iff in T as [A B];apply Z.leb_le in A,B);unfold minimum,maximum,fallback in *;lia. Qed.
Lemma raw_preserved n : 1<=n<=maximum -> raw_error (Some n)= -n.
Proof. intros [A B];apply Z.leb_le in A,B;change ((if (1<=?n) && (n<=?maximum) then -n else -fallback)= -n);now rewrite A,B. Qed.

(* A zero-length FUA write at sector zero is a flush, not a byte write and
   not the successful empty non-FUA operation. Classify before checking for
   a data buffer; Linux need not supply one for a barrier. *)
Inductive route := OrdinaryWrite | BarrierOnly | InvalidAddress.
Definition route_write (empty fua at_zero:bool) :=
 if empty && fua then if at_zero then BarrierOnly else InvalidAddress else OrdinaryWrite.
Theorem barrier_only_exact empty fua z :
 (route_write empty fua z=BarrierOnly <-> empty=true /\ fua=true /\ z=true) /\
 (route_write empty fua z=InvalidAddress <-> empty=true /\ fua=true /\ z=false).
Proof. destruct empty,fua,z;cbn;intuition discriminate. Qed.

(* A barrier-only write does not transfer bytes. Access must permit writing
   before a flush is submitted. The submitted result is returned unchanged. *)
Definition barrier_result {E:Type} (writable empty fua zero:bool) (flushed:unit+E) :=
 match route_write empty fua zero with
 | BarrierOnly => if writable then Some flushed else None
 | _ => None end.
Theorem barrier_result_exact {E} w e f z (flushed result:unit+E) :
 barrier_result w e f z flushed=Some result <->
 w=true /\ e=true /\ f=true /\ z=true /\ result=flushed.
Proof. destruct w,e,f,z;cbn;intuition congruence. Qed.
