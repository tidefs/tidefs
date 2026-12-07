
(** val fst : ('a1 * 'a2) -> 'a1 **)

let fst = function
| (x, _) -> x

(** val snd : ('a1 * 'a2) -> 'a2 **)

let snd = function
| (_, y) -> y

(** val length : 'a1 list -> int **)

let rec length = function
| [] -> 0
| _ :: l' -> Stdlib.Int.succ (length l')

module Nat =
 struct
 end

(** val map : ('a1 -> 'a2) -> 'a1 list -> 'a2 list **)

let rec map f = function
| [] -> []
| a :: l0 -> (f a) :: (map f l0)

(** val count_occ : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 -> int **)

let rec count_occ eq_dec l x =
  match l with
  | [] -> 0
  | y :: tl ->
    let n = count_occ eq_dec tl x in
    if eq_dec y x then Stdlib.Int.succ n else n

(** val list_eq_dec : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 list -> bool **)

let rec list_eq_dec eq_dec l l' =
  match l with
  | [] -> (match l' with
           | [] -> true
           | _ :: _ -> false)
  | a :: l0 ->
    (match l' with
     | [] -> false
     | a0 :: l1 -> if eq_dec a a0 then list_eq_dec eq_dec l0 l1 else false)

(** val forallb : ('a1 -> bool) -> 'a1 list -> bool **)

let rec forallb f = function
| [] -> true
| a :: l0 -> (&&) (f a) (forallb f l0)

type digit =
| A
| B
| C
| D

(** val alphabet : digit list **)

let alphabet =
  A :: (B :: (C :: (D :: [])))

(** val eqd : digit -> digit -> bool **)

let eqd x y =
  match x with
  | A -> (match y with
          | A -> true
          | _ -> false)
  | B -> (match y with
          | B -> true
          | _ -> false)
  | C -> (match y with
          | C -> true
          | _ -> false)
  | D -> (match y with
          | D -> true
          | _ -> false)

(** val eqw : digit list -> digit list -> bool **)

let eqw =
  list_eq_dec eqd

type word = digit list

(** val tails : digit -> word list -> digit list list **)

let rec tails d = function
| [] -> []
| w :: rest ->
  (match w with
   | [] -> tails d rest
   | h :: t -> if eqd h d then t :: (tails d rest) else tails d rest)

(** val once : int -> word list -> bool **)

let rec once depth xs =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> (=) (count_occ eqw xs []) (Stdlib.Int.succ 0))
    (fun k -> forallb (fun d -> once k (tails d xs)) alphabet)
    depth

(** val exact : int -> word list -> bool **)

let exact n xs =
  (&&) (forallb (fun w -> (=) (length w) n) xs) (once n xs)

type object_state =
| Gone
| Present of bool * bool * bool

(** val proper : object_state -> bool **)

let proper = function
| Gone -> false
| Present (r, e, l) -> (&&) ((&&) r e) l

(** val entries_ok : (word * object_state) list -> bool **)

let entries_ok xs =
  (&&)
    (exact (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ 0)))))) (map fst xs))
    (forallb (fun x -> proper (snd x)) xs)

(** val files_row :
    (word * object_state) list -> (word * object_state) list -> bool **)

let files_row single multi =
  (&&) (entries_ok single) (entries_ok multi)
