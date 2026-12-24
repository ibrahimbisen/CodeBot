import { describe, expect, it } from "vitest";
import { browserAddressUrl, browserCompletion } from "./browser-suggestions";

describe("an address that a person types", () => {
  it("opens this computer and the local network without encryption, as Chrome does", () => {
    expect(browserAddressUrl("localhost:3000")).toBe("http://localhost:3000");
    expect(browserAddressUrl("127.0.0.1:8080/form")).toBe("http://127.0.0.1:8080/form");
    expect(browserAddressUrl("[::1]:8080")).toBe("http://[::1]:8080");
    expect(browserAddressUrl("shop.localhost:3000")).toBe("http://shop.localhost:3000");
    expect(browserAddressUrl("printer.local")).toBe("http://printer.local");
    expect(browserAddressUrl("https://localhost:3000")).toBe("https://localhost:3000");
  });

  it("opens each other site encrypted and searches for the rest", () => {
    expect(browserAddressUrl("example.com")).toBe("https://example.com");
    expect(browserAddressUrl("latest.org/news")).toBe("https://latest.org/news");
    expect(browserAddressUrl("http://example.com")).toBe("http://example.com");
    expect(browserAddressUrl("local weather")).toContain("google.com/search");
    expect(browserAddressUrl("test")).toContain("google.com/search");
  });
});

describe("the completion of an address", () => {
  const order = { url: "http://localhost:3000/orders/7", title: "Order", visits: 9 };
  const history = [order, { url: "https://example.com/", title: "Example", visits: 1 }];

  it("completes a part of an address", () => {
    expect(browserCompletion("localh", history)).toBe(order);
    expect(browserCompletion("localhost:3000/or", history)).toBe(order);
  });

  it("opens a complete address as it is", () => {
    expect(browserCompletion("localhost:3000", history)).toBeUndefined();
    expect(browserCompletion("localhost:3000/orders", history)).toBeUndefined();
    expect(browserCompletion("example.com", history)).toBeUndefined();
  });
});
