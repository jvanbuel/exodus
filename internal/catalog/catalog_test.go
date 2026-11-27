package catalog

import "testing"

func TestEmbeddedCatalogIsValid(t *testing.T) {
	c, err := Parse(rawCatalog)
	if err != nil {
		t.Fatal(err)
	}
	if len(c.Vendors) < 50 || len(c.Alternatives) < 50 {
		t.Fatalf("catalog unexpectedly small: %d vendors, %d alternatives", len(c.Vendors), len(c.Alternatives))
	}
	for _, a := range c.Alternatives {
		if a.Name == "" || a.URL == "" || a.Country == "" || a.Description == "" {
			t.Errorf("alternative %q is missing name/url/country/description", a.ID)
		}
		if r := a.Region(); r == "Other" {
			t.Errorf("alternative %q has non-European country %q", a.ID, a.Country)
		}
	}
	for _, v := range c.Vendors {
		if len(v.Alternatives) == 0 {
			t.Errorf("vendor %q has no alternatives", v.ID)
		}
		for alt := range v.Env {
			if _, ok := c.Alternative(alt); !ok {
				t.Errorf("vendor %q: env for unknown alternative %q", v.ID, alt)
			}
		}
	}
}

func TestRegion(t *testing.T) {
	for in, want := range map[string]string{"FR": "EU", "NO": "EEA", "CH": "Europe", "UK": "Europe", "US": "Other", "OSS": "OSS"} {
		if got := Region(in); got != want {
			t.Errorf("Region(%s) = %s, want %s", in, got, want)
		}
	}
}
